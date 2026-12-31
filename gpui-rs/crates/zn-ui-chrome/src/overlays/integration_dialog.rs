//! Native GPUI modal dialogs for word processor integration (LibreOffice, WordCraft, Microsoft Word):
//! - `"citation"`: Add / Edit Citation picker with instant library search, cluster chips, and locator/prefix/suffix options.
//! - `"prefs"`: Document Preferences (citation style filter, locale, footnote/endnote display, update options).
//! - `"bibliography"`: Edit Bibliography summary and entry omit/include review.

use std::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_ui_state::{
    ActiveDialog, AppState, CiteEngine, CitePreviewSample, ItemSummary, UNIVERSAL_CITE_DIALOG_KIND,
    UniversalCiteFormat, UniversalCiteItem, format_latex_cluster, format_pandoc_cluster,
    format_scannable_cluster,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, WindowDragState, ZnTextInput, button,
    client_decorations, icon, item_type_icon, parse_hex_color, scroll_thumb_overlay, toggle_switch,
    window_drag_area, window_frame, with_alpha,
};

use super::edge_cite_sidebar::{
    StandaloneStylePickerState, cite_settings_tooltip, render_standalone_cite_settings,
};
use super::{MiniJson, dialog_description, dialog_title, parse_mini_json};

/// Preferred native floating window title and initial dimensions `(title, width, height)` for an
/// integration dialog kind (`"citation"`, `"prefs"`, `"bibliography"`).
///
/// Citation pickers open compact (`560×340`) when empty and expand dynamically via
/// [`integration_dialog_desired_size`] once items are selected into the cluster.
pub fn integration_dialog_window_spec(
    kind: &str,
    editing_existing: bool,
    is_note: bool,
) -> (&'static str, f32, f32) {
    let (w, h) = integration_dialog_desired_size(kind, editing_existing, true);
    let title = match kind {
        UNIVERSAL_CITE_DIALOG_KIND => "Zinc — Citation Manager",
        "citation" => {
            if is_note {
                "Zinc — Insert Note"
            } else if editing_existing {
                "Zinc — Edit Citation"
            } else {
                "Zinc — Add Citation"
            }
        }
        "prefs" => "Zinc — Document Preferences",
        "bibliography" => "Zinc — Edit Bibliography",
        _ => "Zinc — Word Processor",
    };
    (title, w, h)
}

/// Localized floating window title for an integration dialog.
pub fn integration_dialog_window_title(
    kind: &str,
    editing_existing: bool,
    is_note: bool,
) -> SharedString {
    zn_ui_theme::tr(match kind {
        UNIVERSAL_CITE_DIALOG_KIND => zn_i18n::MsgId::IntWinCiteManager,
        "citation" => {
            if is_note {
                zn_i18n::MsgId::IntWinInsertNote
            } else if editing_existing {
                zn_i18n::MsgId::IntWinEditCitation
            } else {
                zn_i18n::MsgId::IntWinAddCitation
            }
        }
        "prefs" => zn_i18n::MsgId::IntWinDocPrefs,
        "bibliography" => zn_i18n::MsgId::IntWinEditBib,
        _ => zn_i18n::MsgId::IntWinWordProc,
    })
}

/// Dynamic floating window dimensions `(width, height)` tailored to the active dialog's content
/// so empty pickers stay compact without dead vertical space and Document Preferences never clips.
pub fn integration_dialog_desired_size(
    kind: &str,
    has_cluster_items: bool,
    has_bib_entries: bool,
) -> (f32, f32) {
    match kind {
        UNIVERSAL_CITE_DIALOG_KIND => {
            if has_cluster_items {
                (600.0, 660.0)
            } else {
                (600.0, 440.0)
            }
        }
        "citation" => {
            if has_cluster_items {
                (600.0, 580.0)
            } else {
                (600.0, 390.0)
            }
        }
        "prefs" => (580.0, 610.0),
        "bibliography" => {
            if has_bib_entries {
                (560.0, 420.0)
            } else {
                (560.0, 220.0)
            }
        }
        _ => (520.0, 260.0),
    }
}

/// Padding (16 + 16) and border (1 + 1) around the content of the standalone window.
const ROOT_FRAME_H: f32 = 34.0;

/// The standalone window's height on a screen with `screen_h` usable pixels: `wanted`, or less
/// so that the window and a title bar still fit.
fn fit_window_height(wanted: f32, screen_h: Option<f32>) -> f32 {
    const TITLE_BAR_H: f32 = 40.0;
    screen_h.map_or(wanted, |screen| wanted.min(screen - TITLE_BAR_H))
}

const MAX_CITATION_RESULTS: usize = 40;
const MAX_ANNOTATION_RESULTS: usize = 60;
const MAX_LIBRARY_BROWSER_ITEMS: usize = 200;

/// Active tab inside the citation picker (`Citations` | `Annotations` | `Library`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PickerMode {
    #[default]
    Citations,
    Annotations,
    Library,
}

/// PDF annotation row shown in the citation picker's **Annotations** mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnnotationEntry {
    pub key: String,
    pub attachment_key: String,
    pub parent_item_key: String,
    pub item_title: String,
    pub item_creators: String,
    pub item_year: Option<i64>,
    pub citation_key: Option<String>,
    pub text: String,
    pub comment: String,
    pub color: String,
    pub page_label: String,
    pub ann_type: String,
    pub sort_index: String,
    pub library_id: i64,
}

impl AnnotationEntry {
    pub(crate) fn snippet(&self) -> String {
        let t = self.text.trim();
        if !t.is_empty() {
            return t.to_owned();
        }
        let c = self.comment.trim();
        if !c.is_empty() {
            return c.to_owned();
        }
        match self.ann_type.as_str() {
            "note" => zn_ui_theme::tr(zn_i18n::MsgId::IntAnnotStickyNote).to_string(),
            "image" => zn_ui_theme::tr(zn_i18n::MsgId::IntAnnotImageSel).to_string(),
            "ink" => zn_ui_theme::tr(zn_i18n::MsgId::IntAnnotInk).to_string(),
            _ => "(Annotation)".to_owned(),
        }
    }

    pub(crate) fn display_item_title(&self) -> &str {
        let t = self.item_title.trim();
        if t.is_empty() { "(Untitled)" } else { t }
    }
}

/// Library ranking metadata ordered by how many items in each library are cited in the current document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LibraryRankEntry {
    pub library_id: i64,
    pub name: String,
    pub cited_count: usize,
}

/// Flattened, indented collection row for the citation picker's **Library** browser mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserCollectionRow {
    pub key: String,
    pub name: String,
    pub parent_key: Option<String>,
    pub item_count: i64,
    pub depth: usize,
}

const LOCALE_OPTIONS: &[(&str, &str)] = &[
    ("en-US", "English (US)"),
    ("en-GB", "English (UK)"),
    ("de-DE", "Deutsch"),
    ("fr-FR", "Français"),
    ("es-ES", "Español"),
];

pub(super) const BUNDLED_STYLES: &[(&str, &str, &str)] = &[
    ("apa", "American Psychological Association 7th edition", "author-date"),
    ("vancouver", "Vancouver", "numeric"),
    ("ieee", "IEEE", "numeric"),
    ("chicago-author-date", "Chicago Manual of Style (author-date)", "author-date"),
    ("chicago-note-bibliography", "Chicago Manual of Style (notes, shortened)", "note"),
    ("chicago-notes-bibliography", "Chicago Manual of Style (notes, full)", "note"),
    ("harvard-cite-them-right", "Cite Them Right — Harvard", "author-date"),
    ("mla", "Modern Language Association 9th edition", "author-date"),
    ("nature", "Nature", "numeric"),
    ("science", "Science", "numeric"),
    ("the-lancet", "The Lancet", "numeric"),
    ("bmj", "BMJ", "numeric"),
    ("new-england-journal-of-medicine", "New England Journal of Medicine", "numeric"),
    ("jama", "JAMA", "numeric"),
    ("american-medical-association", "American Medical Association", "numeric"),
    ("cell", "Cell", "author-date"),
    ("plos-one", "PLOS ONE", "numeric"),
    ("springer-basic-author-date", "Springer — Basic (author-date)", "author-date"),
    ("elsevier-vancouver", "Elsevier — Vancouver", "numeric"),
    ("elsevier-harvard", "Elsevier — Harvard", "author-date"),
    ("american-chemical-society", "American Chemical Society", "numeric"),
    ("american-institute-of-physics", "American Institute of Physics", "numeric"),
    ("american-mathematical-society", "American Mathematical Society", "numeric"),
    ("royal-society-of-chemistry", "Royal Society of Chemistry", "numeric"),
    ("oscola", "OSCOLA", "note"),
    ("bluebook-law-review", "Bluebook Law Review", "note"),
    ("modern-humanities-research-association", "MHRA (notes)", "note"),
    ("turabian-fullnote-bibliography", "Turabian 9th edition (full note)", "note"),
    ("pnas", "PNAS", "numeric"),
    ("frontiers", "Frontiers", "author-date"),
    ("mdpi", "MDPI", "numeric"),
    ("american-sociological-association", "American Sociological Association", "author-date"),
    ("american-political-science-association", "American Political Science Association", "author-date"),
    ("american-anthropological-association", "American Anthropological Association", "author-date"),
    ("din-1505-2", "DIN 1505-2", "author-date"),
    ("associacao-brasileira-de-normas-tecnicas", "ABNT", "author-date"),
    ("china-national-standard-gb-t-7714-2015-numeric", "GB/T 7714-2015 (numeric)", "numeric"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClusterItem {
    pub key: Option<String>,
    pub existing_idx: Option<usize>,
    pub title: String,
    pub creators: String,
    pub year: String,
    pub citation_key: Option<String>,
    pub locator: String,
    pub label: String,
    pub prefix: String,
    pub suffix: String,
    pub suppress_author: bool,
    pub author_only: bool,
}

impl ClusterItem {
    pub(crate) fn chip_label(&self) -> String {
        let base = if !self.creators.trim().is_empty() {
            first_creator_short(&self.creators)
        } else if !self.title.trim().is_empty() {
            truncate_chars(self.title.trim(), 24)
        } else if let Some(ref ck) = self.citation_key {
            format!("@{ck}")
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::IntChipFallback).to_string()
        };
        let mut out = if !self.year.trim().is_empty() {
            format!("{base} ({})", self.year.trim())
        } else {
            base
        };
        if !self.locator.trim().is_empty() {
            out.push_str(&format!(", {}", self.locator.trim()));
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CitationPayload {
    pub is_note: bool,
    pub unsorted: bool,
    pub style: String,
    pub items: Vec<ClusterItem>,
    pub cited_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StyleOption {
    pub id: String,
    pub title: String,
    pub category: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocPrefsPayload {
    pub style: String,
    pub locale: String,
    pub note_type: i64,
    pub field_type: String,
    pub supported_notes: Vec<String>,
    pub delay_citation_updates: bool,
    pub automatic_journal_abbreviations: bool,
    pub is_new: bool,
    pub extra_styles: Vec<StyleOption>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BibEntry {
    pub key: Option<String>,
    pub text: String,
    pub default_text: String,
    pub cited: bool,
    pub uncited: bool,
    pub omitted: bool,
    pub custom: bool,
}

/// Standalone or embedded GPUI view for interactive word-processor dialogs (`Add Citation`,
/// `Document Preferences`, `Edit Bibliography`).
///
/// When `standalone` is `true`, this view is mounted as the root of its own compact floating
/// OS window so the main Zinc desktop library never pops up behind the citation picker.
/// When `standalone` is `false`, it renders the inner dialog body inside `OverlayHostView`
/// (used on web / `wasm32` and single-window headless UI tests).
pub struct IntegrationDialogView {
    pub(crate) state: Entity<AppState>,
    pub(crate) integration_dialog: IntegrationDialogState,
    style_picker: StandaloneStylePickerState,
    results_scroll: ScrollHandle,
    lib_left_scroll: ScrollHandle,
    lib_right_scroll: ScrollHandle,
    settings_scroll: ScrollHandle,
    focus_handle: FocusHandle,
    needs_input_focus: bool,
    needs_settings_focus: bool,
    settings_open: bool,
    standalone: bool,
    last_window_title: Option<SharedString>,
    last_window_size: Option<(f32, f32)>,
    /// Set while the screen is too short for the standalone window: the height its content
    /// keeps, and scrolls in.
    scrolled_content_h: Option<f32>,
    /// Where the desktop draws no title bar (GNOME on Wayland), the strip along the top of the
    /// standalone window moves it.
    window_drag: WindowDragState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IntegrationDialogObserveSnapshot {
    open_dialog_sig: Option<u64>,
    cite_style: String,
    effective_format: UniversalCiteFormat,
    universal_pinned: bool,
    universal_app_name_hash: u64,
    universal_latex_command: String,
    items_rev: u64,
    items_len: usize,
    library_id: i64,
    cite_engine: CiteEngine,
    cite_preview_sample: CitePreviewSample,
    cite_preview_pending: bool,
    cite_preview_hash: u64,
    default_format: UniversalCiteFormat,
    hotkey_enabled: bool,
    hotkey: String,
    edge_tab_enabled: bool,
    last_toast_hash: u64,
    theme_sig: u64,
}

impl IntegrationDialogObserveSnapshot {
    fn from_state(st: &AppState, theme: Option<&ThemeTokens>) -> Self {
        let open_dialog_sig = match st.open_dialog.as_ref() {
            Some(ActiveDialog::IntegrationDialog(p)) => {
                let mut h = DefaultHasher::new();
                p.id.hash(&mut h);
                p.secret.hash(&mut h);
                p.kind.hash(&mut h);
                p.payload.to_string().hash(&mut h);
                Some(h.finish())
            }
            _ => None,
        };
        if open_dialog_sig.is_none() {
            return Self {
                open_dialog_sig: None,
                cite_style: String::new(),
                effective_format: UniversalCiteFormat::default(),
                universal_pinned: false,
                universal_app_name_hash: 0,
                universal_latex_command: String::new(),
                items_rev: 0,
                items_len: 0,
                library_id: 0,
                cite_engine: CiteEngine::default(),
                cite_preview_sample: CitePreviewSample::default(),
                cite_preview_pending: false,
                cite_preview_hash: 0,
                default_format: UniversalCiteFormat::default(),
                hotkey_enabled: false,
                hotkey: String::new(),
                edge_tab_enabled: false,
                last_toast_hash: 0,
                theme_sig: 0,
            };
        }
        let cite_preview_hash = match st.cite_preview_active.as_ref() {
            Some(out) => {
                let mut h = DefaultHasher::new();
                out.citation.hash(&mut h);
                out.bibliography.hash(&mut h);
                out.error.hash(&mut h);
                h.finish()
            }
            None => 0,
        };
        let universal_app_name_hash = {
            let mut h = DefaultHasher::new();
            st.universal_picker_app_name().hash(&mut h);
            h.finish()
        };
        let last_toast_hash = match st.visible_toasts().last() {
            Some(t) => {
                let mut h = DefaultHasher::new();
                t.id.hash(&mut h);
                t.title.hash(&mut h);
                h.finish()
            }
            None => 0,
        };
        Self {
            open_dialog_sig,
            cite_style: st.cite_style.clone(),
            effective_format: st.effective_universal_picker_format(),
            universal_pinned: st.universal_picker_pinned,
            universal_app_name_hash,
            universal_latex_command: st.universal_picker_latex_command.clone(),
            items_rev: st.list_rows_revision(),
            items_len: st.items.len(),
            library_id: st.library_id,
            cite_engine: st.cite_engine,
            cite_preview_sample: st.cite_preview_sample,
            cite_preview_pending: st.cite_preview_pending,
            cite_preview_hash,
            default_format: st.universal_picker_default_format,
            hotkey_enabled: st.universal_picker_hotkey_enabled,
            hotkey: st.universal_picker_hotkey.clone(),
            edge_tab_enabled: st.universal_picker_edge_tab_enabled,
            last_toast_hash,
            theme_sig: crate::sidebar::hash_theme_sig(st, theme),
        }
    }
}

impl IntegrationDialogView {
    pub fn new(state: Entity<AppState>, standalone: bool, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let mut integration_dialog = IntegrationDialogState::new(cx);
        let style_picker =
            StandaloneStylePickerState::new(|this: &mut Self, cx| this.handle_escape(cx), cx);

        let mut last_snapshot = IntegrationDialogObserveSnapshot::from_state(
            state.read(cx),
            cx.try_global::<ThemeTokens>(),
        );
        cx.observe(&state, move |this, state_entity, cx| {
            zn_ui_theme::hot_call(|| {
                let next = IntegrationDialogObserveSnapshot::from_state(
                    state_entity.read(cx),
                    cx.try_global::<ThemeTokens>(),
                );
                if next == last_snapshot {
                    return;
                }
                let was_open = last_snapshot.open_dialog_sig.is_some();
                let is_open = next.open_dialog_sig.is_some();
                last_snapshot = next;
                if !is_open && !was_open {
                    return;
                }

                if let Some(ActiveDialog::IntegrationDialog(pending_dlg)) =
                    state_entity.read(cx).open_dialog.clone()
                {
                    let was_synced = this.integration_dialog.synced_id.as_deref()
                        == Some(pending_dlg.id.as_str());
                    if !was_synced {
                        let payload_json = pending_dlg.payload.to_string();
                        this.integration_dialog.sync_from_dialog(
                            &pending_dlg.id,
                            &pending_dlg.secret,
                            &pending_dlg.kind,
                            &payload_json,
                            &state_entity,
                            cx,
                        );
                        this.needs_input_focus =
                            matches!(pending_dlg.kind.as_str(), "citation" | UNIVERSAL_CITE_DIALOG_KIND | "prefs");
                        this.settings_open = false;
                        this.needs_settings_focus = false;
                    }
                    if this.integration_dialog.is_universal() {
                        let st = state_entity.read(cx);
                        if this.integration_dialog.citation_style_label != st.cite_style {
                            this.integration_dialog.citation_style_label = st.cite_style.clone();
                            this.integration_dialog.invalidate_preview_cache();
                        }
                        let eff = st.effective_universal_picker_format();
                        if this.integration_dialog.universal_format != eff {
                            this.integration_dialog.universal_format = eff;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();

        let initial_dialog = state.read(cx).open_dialog.clone();
        let needs_input_focus =
            if let Some(ActiveDialog::IntegrationDialog(ref pending_dlg)) = initial_dialog {
                let payload_json = pending_dlg.payload.to_string();
                integration_dialog.sync_from_dialog(
                    &pending_dlg.id,
                    &pending_dlg.secret,
                    &pending_dlg.kind,
                    &payload_json,
                    &state,
                    cx,
                );
                matches!(pending_dlg.kind.as_str(), "citation" | UNIVERSAL_CITE_DIALOG_KIND | "prefs")
            } else {
                false
            };

        Self {
            state,
            integration_dialog,
            style_picker,
            results_scroll: ScrollHandle::new(),
            lib_left_scroll: ScrollHandle::new(),
            lib_right_scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            focus_handle,
            needs_input_focus,
            needs_settings_focus: false,
            settings_open: false,
            standalone,
            last_window_title: None,
            last_window_size: None,
            scrolled_content_h: None,
            window_drag: WindowDragState::default(),
        }
    }

    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            if let Some(ActiveDialog::IntegrationDialog(pending)) = st.open_dialog.clone() {
                st.answer_integration_dialog(&pending.id, &pending.secret, None, cx);
                return;
            }
            st.open_dialog = None;
            cx.notify();
        });
    }

    pub fn handle_escape(&mut self, cx: &mut Context<Self>) {
        if self.integration_dialog.is_universal() && self.settings_open {
            self.settings_open = false;
            self.needs_input_focus = true;
            cx.notify();
            return;
        }
        if self.integration_dialog.is_universal() && self.state.read(cx).universal_picker_pinned {
            self.integration_dialog.clear_selection_and_query(cx);
            cx.notify();
        } else {
            self.close_dialog(cx);
        }
    }

    pub fn settings_open_for_test(&self) -> bool {
        self.settings_open
    }

    pub fn style_search_focus_handle(&self, cx: &App) -> FocusHandle {
        self.style_picker.focus_handle(cx)
    }

    pub fn live_copied_text_for_test(&self) -> Option<&str> {
        self.integration_dialog.live_copied_text.as_deref()
    }

    fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = !self.settings_open;
        if self.settings_open {
            self.needs_settings_focus = true;
            self.style_picker
                .ensure_repo_loaded_if_cached(|this: &mut Self| &mut this.style_picker, cx);
            self.state.update(cx, |st, cx| st.ensure_cite_preview(cx));
        } else {
            self.needs_input_focus = true;
        }
        cx.notify();
    }

    fn on_cite_style_changed(&mut self, cx: &mut Context<Self>) {
        if self.integration_dialog.is_universal() && !self.integration_dialog.cluster.is_empty() {
            let state = self.state.clone();
            self.integration_dialog.sync_universal_cluster(&state, cx);
        }
        cx.notify();
    }

    pub fn submit_dialog(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        self.integration_dialog.submit(&state, cx);
    }

    pub fn set_universal_format(
        &mut self,
        format: UniversalCiteFormat,
        cx: &mut Context<Self>,
    ) {
        if self.integration_dialog.universal_format == format {
            return;
        }
        self.integration_dialog.universal_format = format;
        self.state.update(cx, |st, cx| {
            st.set_universal_picker_last_format(format, cx);
        });
        if self.integration_dialog.is_universal() && !self.integration_dialog.cluster.is_empty() {
            let state = self.state.clone();
            self.integration_dialog.sync_universal_cluster(&state, cx);
        }
        cx.notify();
    }

    pub fn input_focus_handle(&self, cx: &App) -> FocusHandle {
        self.integration_dialog.focus_handle(cx)
    }

    pub fn locator_focus_handle(&self, cx: &App) -> FocusHandle {
        self.integration_dialog.locator_input.read(cx).focus_handle(cx)
    }

    pub fn universal_format(&self) -> UniversalCiteFormat {
        self.integration_dialog.universal_format
    }

    pub fn cluster_len(&self) -> usize {
        self.integration_dialog.cluster.len()
    }

    pub fn universal_live_preview(&self) -> Option<String> {
        if !self.integration_dialog.is_universal() || self.integration_dialog.cluster.is_empty() {
            return None;
        }
        let preview_items = self.integration_dialog.to_universal_items();
        let style_label = if self.integration_dialog.citation_style_label.is_empty() {
            "APA"
        } else {
            self.integration_dialog.citation_style_label.as_str()
        };
        Some(match self.integration_dialog.universal_format {
            UniversalCiteFormat::Latex => format_latex_cluster(
                &preview_items,
                &self.integration_dialog.universal_latex_command,
            ),
            UniversalCiteFormat::Pandoc => format_pandoc_cluster(&preview_items),
            UniversalCiteFormat::Scannable => format_scannable_cluster(&preview_items),
            UniversalCiteFormat::PlainText => zn_ui_theme::tf(
                zn_i18n::MsgId::CiteFmtDetailPlain,
                &[("style", zn_i18n::Arg::Text(&style_label))],
            )
            .to_string(),
            UniversalCiteFormat::Formatted => zn_ui_theme::tf(
                zn_i18n::MsgId::CiteFmtDetailRich,
                &[("style", zn_i18n::Arg::Text(&style_label))],
            )
            .to_string(),
            UniversalCiteFormat::Bibliography => zn_ui_theme::tf(
                zn_i18n::MsgId::CiteFmtDetailBib,
                &[("style", zn_i18n::Arg::Text(&style_label))],
            )
            .to_string(),
        })
    }

    fn sync_from_state_if_needed(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveDialog::IntegrationDialog(pending_dlg)) =
            self.state.read(cx).open_dialog.clone()
        {
            if self.integration_dialog.synced_id.as_deref() != Some(pending_dlg.id.as_str()) {
                let payload_json = pending_dlg.payload.to_string();
                let state = self.state.clone();
                self.integration_dialog.sync_from_dialog(
                    &pending_dlg.id,
                    &pending_dlg.secret,
                    &pending_dlg.kind,
                    &payload_json,
                    &state,
                    cx,
                );
                self.needs_input_focus =
                    matches!(pending_dlg.kind.as_str(), "citation" | UNIVERSAL_CITE_DIALOG_KIND | "prefs");
                self.settings_open = false;
                self.needs_settings_focus = false;
            }
        }
    }
}

impl Focusable for IntegrationDialogView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for IntegrationDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        zn_ui_theme::hot_call(|| {
            self.sync_from_state_if_needed(cx);

            if self.settings_open && self.needs_settings_focus {
                self.needs_settings_focus = false;
                let fh = self.focus_handle.clone();
                window.focus(&fh, cx);
            } else if !self.settings_open && self.needs_input_focus {
                self.needs_input_focus = false;
                let fh = self.integration_dialog.focus_handle(cx);
                window.focus(&fh, cx);
            }

            let theme = cx.global::<ThemeTokens>().clone();
            let pending = match self.state.read(cx).open_dialog.clone() {
                Some(ActiveDialog::IntegrationDialog(p)) => Some(p),
                _ => None,
            };

            if !self.standalone {
                return match pending {
                    Some(p) => {
                        let payload_json = p.payload.to_string();
                        self.render_integration_dialog(
                            &p.id,
                            &p.secret,
                            &p.kind,
                            &payload_json,
                            &theme,
                            cx,
                        )
                    }
                    None => div().into_any_element(),
                };
            }

            let body = match pending {
                Some(p) => {
                    let has_cluster = !self.integration_dialog.cluster.is_empty()
                        || (self.integration_dialog.is_universal() && self.settings_open);
                    let has_bib = !self.integration_dialog.bib_entries.is_empty();
                    let title = integration_dialog_window_title(
                        &p.kind,
                        self.integration_dialog.editing_existing,
                        self.integration_dialog.is_note,
                    );
                    if self.last_window_title.as_ref() != Some(&title) {
                        window.set_window_title(title.as_ref());
                        self.last_window_title = Some(title);
                    }
                    let (w, h) = integration_dialog_desired_size(&p.kind, has_cluster, has_bib);
                    // The window grows with large interface text, so its rows still fit.
                    let desired = (crate::grow(theme.scale, w), crate::grow(theme.scale, h));
                    if self.last_window_size != Some(desired) {
                        let screen_h = window
                            .display(cx)
                            .map(|d| f32::from(d.visible_bounds().size.height));
                        let height = fit_window_height(desired.1, screen_h);
                        self.scrolled_content_h =
                            (height < desired.1).then_some(desired.1 - ROOT_FRAME_H);
                        let cur = window.viewport_size();
                        let cur_w = f32::from(cur.width);
                        let cur_h = f32::from(cur.height);
                        if (cur_w - desired.0).abs() > 2.0 || (cur_h - height).abs() > 2.0 {
                            window.resize(gpui::size(px(desired.0), px(height)));
                        }
                        self.last_window_size = Some(desired);
                    }
                    let payload_json = p.payload.to_string();
                    let content = self.render_integration_dialog(
                        &p.id,
                        &p.secret,
                        &p.kind,
                        &payload_json,
                        &theme,
                        cx,
                    );
                    match self.scrolled_content_h {
                        Some(full_h) => div()
                            .id("integration-dialog-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(div().flex().flex_col().h(px(full_h)).child(content))
                            .into_any_element(),
                        None => content,
                    }
                }
                None => div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntWaitingWp)),
                    )
                    .into_any_element(),
            };

            // Slight frosted translucency over native window blur (`WindowBackgroundAppearance::Blurred`)
            // plus a crisp 1px outer hairline so the floating dialog stays legible on white pages.
            let surface_alpha = theme.floating_surface_alpha();
            let draws_title_bar = client_decorations(window).is_some();
            let root = div()
                .id("standalone-integration-dialog-root")
                .track_focus(&self.focus_handle)
                .size_full()
                .flex()
                .flex_col()
                .border_1()
                .border_color(theme.border)
                .bg(with_alpha(theme.popover, surface_alpha))
                .text_color(theme.popover_foreground)
                .font_family(theme.font_sans.clone())
                .p(px(16.))
                .overflow_hidden()
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                    if ev.keystroke.key == "escape" {
                        this.handle_escape(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.integration_dialog.is_universal() && this.settings_open {
                        return;
                    }
                    if this.integration_dialog.is_universal() {
                        if ev.keystroke.modifiers.alt
                            && !ev.keystroke.modifiers.control
                            && !ev.keystroke.modifiers.platform
                        {
                            let idx = match ev.keystroke.key.as_str() {
                                "1" => Some(0),
                                "2" => Some(1),
                                "3" => Some(2),
                                "4" => Some(3),
                                "5" => Some(4),
                                "6" => Some(5),
                                _ => None,
                            };
                            if let Some(fmt) = idx.and_then(UniversalCiteFormat::from_index) {
                                this.set_universal_format(fmt, cx);
                                cx.stop_propagation();
                                return;
                            }
                        }
                        if ev.keystroke.key == "tab"
                            && !ev.keystroke.modifiers.control
                            && !ev.keystroke.modifiers.platform
                            && !ev.keystroke.modifiers.alt
                        {
                            let next = if ev.keystroke.modifiers.shift {
                                this.integration_dialog.universal_format.prev()
                            } else {
                                this.integration_dialog.universal_format.next()
                            };
                            this.set_universal_format(next, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if ev.keystroke.key == "enter"
                            && (ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform)
                        {
                            if this.integration_dialog.cluster.is_empty() {
                                let query = this
                                    .integration_dialog
                                    .search_input
                                    .read(cx)
                                    .text()
                                    .to_owned();
                                let next_match = {
                                    let st = this.state.read(cx);
                                    filter_library_items(&st.items, &query, false)
                                        .first()
                                        .copied()
                                        .cloned()
                                };
                                if let Some(item) = next_match {
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .add_library_item_with_state(&item, &state, cx);
                                }
                            }
                            if !this.integration_dialog.cluster.is_empty() {
                                let state = this.state.clone();
                                this.integration_dialog.submit(&state, cx);
                                cx.stop_propagation();
                            }
                        }
                    }
                }))
                .child(body)
                // No title bar from the desktop: the top padding moves the window instead.
                .when(draws_title_bar, |root| {
                    root.child(
                        window_drag_area("integration-dialog-drag-area", &self.window_drag)
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(12.)),
                    )
                });
            // The dialog draws its own border; add only the resize edges.
            window_frame(root, false, window, &theme)
        })
    }
}

/// Interactive state for the active word-processor dialog inside `IntegrationDialogView`.
pub(crate) struct IntegrationDialogState {
    pub synced_id: Option<String>,
    pub dialog_id: String,
    pub secret: String,
    pub kind: String,

    // Shared filter/search box (used for library search in "citation" and style filter in "prefs").
    pub search_input: Entity<ZnTextInput>,

    // Citation picker state
    pub picker_mode: PickerMode,
    pub is_note: bool,
    pub unsorted: bool,
    pub citation_style_label: String,
    pub editing_existing: bool,
    pub cluster: Vec<ClusterItem>,
    pub active_cluster_idx: Option<usize>,
    /// Open-reader page label suggestions keyed by parent item key (`#6015`).
    pub suggested_locators: HashMap<String, String>,
    /// Item keys already cited in the host document (parsed from optional payload `citedKeys`).
    pub cited_keys_from_doc: Vec<String>,
    /// Annotations mode cache and selected annotation chips (`#6037`).
    pub annotations_cache: Vec<AnnotationEntry>,
    pub annotations_loaded: bool,
    pub selected_annotations: Vec<AnnotationEntry>,
    /// Library ranking & Library browser mode state (`#5925`).
    pub ranked_libraries: Vec<LibraryRankEntry>,
    pub item_library_map: HashMap<String, i64>,
    pub library_rank_loaded: bool,
    pub selected_browser_library_id: i64,
    pub selected_browser_collection_key: Option<String>,
    pub browser_collections: Vec<BrowserCollectionRow>,
    pub browser_items: Vec<ItemSummary>,
    pub browser_collection_members: HashMap<String, HashSet<String>>,
    pub browser_loaded_library_id: Option<i64>,
    /// Monotonic revisions bumped whenever library rank or browser items change.
    library_rank_rev: u64,
    browser_items_rev: u64,
    /// Cached filtered citation picker matches (`render_integration_citation`).
    cached_cite_query: String,
    cached_cite_items_rev: u64,
    cached_cite_items_len: usize,
    cached_cite_notes_only: bool,
    cached_cite_rank_rev: u64,
    cached_cite_matches: Vec<ItemSummary>,
    /// Cached filtered library browser matches (`PickerMode::Library`).
    cached_browser_query: String,
    cached_browser_items_rev: u64,
    cached_browser_items_len: usize,
    cached_browser_library_id: Option<i64>,
    cached_browser_col_key: Option<String>,
    cached_browser_notes_only: bool,
    cached_browser_matches: Vec<ItemSummary>,
    /// Cached live formatted citation preview (`#5916`).
    pub preview_signature: Option<String>,
    pub preview_text: Option<String>,
    pub locator_input: Entity<ZnTextInput>,
    pub prefix_input: Entity<ZnTextInput>,
    pub suffix_input: Entity<ZnTextInput>,
    pub universal_format: UniversalCiteFormat,
    pub universal_latex_command: String,
    pub live_copied_text: Option<String>,
    pub universal_copied_flash: Option<String>,
    pub universal_copied_flash_seq: u64,

    // Document preferences state
    pub selected_style: String,
    pub selected_locale: String,
    pub note_type: i64,
    pub field_type: String,
    pub supported_notes: Vec<String>,
    pub delay_citation_updates: bool,
    pub automatic_journal_abbreviations: bool,
    pub is_new_doc: bool,
    pub extra_styles: Vec<StyleOption>,

    // Bibliography state
    pub bib_entries: Vec<BibEntry>,
}

impl IntegrationDialogState {
    /// Create the dialog state and wire its input subscriptions on `IntegrationDialogView`.
    pub(crate) fn new(cx: &mut Context<IntegrationDialogView>) -> Self {
        let search_input =
            cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));
        let locator_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCitePagePlaceholder), cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let prefix_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCitePrefixPlaceholder), cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let suffix_input = cx.new(|cx| {
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteSuffixPlaceholder), cx)
                .with_bordered()
                .with_font_size(12.5)
        });

        cx.subscribe(&search_input, |this, _input, event: &TextInputEvent, cx| {
            zn_ui_theme::hot_call(|| match event {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Cancel => this.handle_escape(cx),
                TextInputEvent::Submit(_) => {
                    if this.integration_dialog.is_citation_kind() {
                        let query = this
                            .integration_dialog
                            .search_input
                            .read(cx)
                            .text()
                            .to_owned();
                        match this.integration_dialog.picker_mode {
                            PickerMode::Annotations => {
                                if !query.trim().is_empty()
                                    || this.integration_dialog.selected_annotations.is_empty()
                                {
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .ensure_annotations_loaded(&state, cx);
                                    let next_ann = filter_annotations(
                                        &this.integration_dialog.annotations_cache,
                                        &query,
                                    )
                                    .iter()
                                    .find(|a| {
                                        !this
                                            .integration_dialog
                                            .selected_annotations
                                            .iter()
                                            .any(|sel| sel.key == a.key)
                                    })
                                    .copied()
                                    .cloned();
                                    if let Some(ann) = next_ann {
                                        this.integration_dialog.toggle_annotation(&ann);
                                        this.integration_dialog
                                            .search_input
                                            .update(cx, |inp, cx| inp.set_text("", cx));
                                        cx.notify();
                                    }
                                } else {
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .convert_selected_annotations(&state, cx);
                                    this.integration_dialog.set_picker_mode(
                                        PickerMode::Citations,
                                        &state,
                                        cx,
                                    );
                                    cx.notify();
                                }
                            }
                            PickerMode::Library => {
                                if !query.trim().is_empty()
                                    || this.integration_dialog.cluster.is_empty()
                                {
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .ensure_library_browser_loaded(&state, cx);
                                    let col_filter = this
                                        .integration_dialog
                                        .selected_browser_collection_key
                                        .as_deref()
                                        .and_then(|k| {
                                            this.integration_dialog
                                                .browser_collection_members
                                                .get(k)
                                        });
                                    let scoped_items: Vec<ItemSummary> = this
                                        .integration_dialog
                                        .browser_items
                                        .iter()
                                        .filter(|item| {
                                            col_filter.is_none_or(|m| m.contains(&item.key))
                                        })
                                        .cloned()
                                        .collect();
                                    let notes_only = this.integration_dialog.is_note;
                                    let filtered =
                                        filter_library_items(&scoped_items, &query, notes_only);
                                    let next_match = filtered
                                        .iter()
                                        .find(|item| {
                                            !this.integration_dialog.cluster.iter().any(|c| {
                                                c.key.as_deref() == Some(item.key.as_str())
                                            })
                                        })
                                        .or_else(|| filtered.first())
                                        .copied()
                                        .cloned();
                                    if let Some(item) = next_match {
                                        this.integration_dialog
                                            .add_library_item_with_state(&item, &state, cx);
                                        if this.integration_dialog.is_universal() {
                                            this.integration_dialog
                                                .sync_universal_cluster(&state, cx);
                                        }
                                        this.integration_dialog
                                            .search_input
                                            .update(cx, |inp, cx| inp.set_text("", cx));
                                        cx.notify();
                                    }
                                } else {
                                    let state = this.state.clone();
                                    this.integration_dialog.submit(&state, cx);
                                }
                            }
                            PickerMode::Citations => {
                                // Match Zotero's Quick Format workflow: pressing Enter with a search
                                // query (or an empty cluster) appends the top match and keeps the picker
                                // open for multi-citation clusters; pressing Enter on an empty search box
                                // once at least one item is selected inserts/copies the citation.
                                if !query.trim().is_empty()
                                    || this.integration_dialog.cluster.is_empty()
                                {
                                    let notes_only = this.integration_dialog.is_note;
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .ensure_library_rank_loaded(&state, cx);
                                    let next_match = {
                                        let st = this.state.read(cx);
                                        let filtered =
                                            filter_library_items(&st.items, &query, notes_only);
                                        let ranked = prioritize_items_by_library_rank(
                                            &filtered,
                                            &this.integration_dialog.ranked_libraries,
                                            &this.integration_dialog.item_library_map,
                                        );
                                        ranked
                                            .iter()
                                            .find(|item| {
                                                !this.integration_dialog.cluster.iter().any(|c| {
                                                    c.key.as_deref() == Some(item.key.as_str())
                                                })
                                            })
                                            .or_else(|| ranked.first())
                                            .copied()
                                            .cloned()
                                    };
                                    if let Some(item) = next_match {
                                        this.integration_dialog
                                            .add_library_item_with_state(&item, &state, cx);
                                        if this.integration_dialog.is_universal() {
                                            this.integration_dialog
                                                .sync_universal_cluster(&state, cx);
                                        }
                                        this.integration_dialog
                                            .search_input
                                            .update(cx, |inp, cx| inp.set_text("", cx));
                                        cx.notify();
                                    }
                                } else {
                                    let state = this.state.clone();
                                    this.integration_dialog.submit(&state, cx);
                                }
                            }
                        }
                    } else if this.integration_dialog.kind == "prefs" {
                        let state = this.state.clone();
                        this.integration_dialog.submit(&state, cx);
                    }
                }
            })
        })
        .detach();

        for (field_kind, inp) in [
            (0u8, &locator_input),
            (1u8, &prefix_input),
            (2u8, &suffix_input),
        ] {
            cx.subscribe(inp, move |this, input, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Changed(_) => {
                        let text = input.read(cx).text().to_owned();
                        if let Some(idx) = this.integration_dialog.active_cluster_idx {
                            if let Some(item) = this.integration_dialog.cluster.get_mut(idx) {
                                match field_kind {
                                    0 => item.locator = text,
                                    1 => item.prefix = text,
                                    _ => item.suffix = text,
                                }
                            }
                        }
                        this.integration_dialog.invalidate_preview_cache();
                        if this.integration_dialog.is_universal() {
                            let state = this.state.clone();
                            this.integration_dialog.sync_universal_cluster(&state, cx);
                        }
                        cx.notify();
                    }
                    TextInputEvent::Cancel => this.handle_escape(cx),
                    TextInputEvent::Submit(_) => {
                        if this.integration_dialog.is_citation_kind()
                            && !this.integration_dialog.cluster.is_empty()
                        {
                            let state = this.state.clone();
                            this.integration_dialog.submit(&state, cx);
                        }
                    }
                })
            })
            .detach();
        }

        Self {
            synced_id: None,
            dialog_id: String::new(),
            secret: String::new(),
            kind: String::new(),
            search_input,
            picker_mode: PickerMode::Citations,
            is_note: false,
            unsorted: false,
            citation_style_label: String::new(),
            editing_existing: false,
            cluster: Vec::new(),
            active_cluster_idx: None,
            suggested_locators: HashMap::new(),
            cited_keys_from_doc: Vec::new(),
            annotations_cache: Vec::new(),
            annotations_loaded: false,
            selected_annotations: Vec::new(),
            ranked_libraries: Vec::new(),
            item_library_map: HashMap::new(),
            library_rank_loaded: false,
            selected_browser_library_id: 1,
            selected_browser_collection_key: None,
            browser_collections: Vec::new(),
            browser_items: Vec::new(),
            browser_collection_members: HashMap::new(),
            browser_loaded_library_id: None,
            library_rank_rev: 0,
            browser_items_rev: 0,
            cached_cite_query: String::new(),
            cached_cite_items_rev: u64::MAX,
            cached_cite_items_len: usize::MAX,
            cached_cite_notes_only: false,
            cached_cite_rank_rev: u64::MAX,
            cached_cite_matches: Vec::new(),
            cached_browser_query: String::new(),
            cached_browser_items_rev: u64::MAX,
            cached_browser_items_len: usize::MAX,
            cached_browser_library_id: None,
            cached_browser_col_key: None,
            cached_browser_notes_only: false,
            cached_browser_matches: Vec::new(),
            preview_signature: None,
            preview_text: None,
            locator_input,
            prefix_input,
            suffix_input,
            universal_format: UniversalCiteFormat::PlainText,
            universal_latex_command: "\\cite".to_owned(),
            live_copied_text: None,
            universal_copied_flash: None,
            universal_copied_flash_seq: 0,
            selected_style: "apa".to_owned(),
            selected_locale: "en-US".to_owned(),
            note_type: 1,
            field_type: "Field".to_owned(),
            supported_notes: Vec::new(),
            delay_citation_updates: false,
            automatic_journal_abbreviations: false,
            is_new_doc: false,
            extra_styles: Vec::new(),
            bib_entries: Vec::new(),
        }
    }

    pub(crate) fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.read(cx).focus_handle(cx)
    }

    pub(crate) fn is_universal(&self) -> bool {
        self.kind == UNIVERSAL_CITE_DIALOG_KIND
    }

    pub(crate) fn is_citation_kind(&self) -> bool {
        matches!(self.kind.as_str(), "citation" | UNIVERSAL_CITE_DIALOG_KIND)
    }

    pub(crate) fn to_universal_items(&self) -> Vec<UniversalCiteItem> {
        self.cluster
            .iter()
            .map(|c| {
                let id = c.key.clone().unwrap_or_default();
                let citekey = c
                    .citation_key
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| id.clone());
                let author = if !c.creators.trim().is_empty() {
                    first_creator_short(&c.creators)
                } else {
                    String::new()
                };
                UniversalCiteItem {
                    id,
                    citekey,
                    author,
                    year: c.year.trim().to_owned(),
                    locator: (!c.locator.trim().is_empty()).then(|| c.locator.trim().to_owned()),
                    label: (!c.label.trim().is_empty()).then(|| c.label.trim().to_owned()),
                    prefix: (!c.prefix.trim().is_empty()).then(|| c.prefix.trim().to_owned()),
                    suffix: (!c.suffix.trim().is_empty()).then(|| c.suffix.trim().to_owned()),
                    suppress_author: c.suppress_author,
                    author_only: c.author_only,
                }
            })
            .collect()
    }

    /// Synchronize local UI state from a newly opened `PendingIntegrationDialog`.
    pub(crate) fn sync_from_dialog(
        &mut self,
        id: &str,
        secret: &str,
        kind: &str,
        payload_json: &str,
        state: &Entity<AppState>,
        cx: &mut Context<IntegrationDialogView>,
    ) {
        if self.synced_id.as_deref() == Some(id) {
            return;
        }
        self.synced_id = Some(id.to_owned());
        self.dialog_id = id.to_owned();
        self.secret = secret.to_owned();
        self.kind = kind.to_owned();

        let fallback_style = state.read(cx).cite_style.clone();

        match kind {
            "citation" | UNIVERSAL_CITE_DIALOG_KIND => {
                let parsed = parse_citation_payload(payload_json);
                self.picker_mode = PickerMode::Citations;
                self.is_note = if kind == UNIVERSAL_CITE_DIALOG_KIND {
                    false
                } else {
                    parsed.is_note
                };
                self.unsorted = parsed.unsorted;
                self.citation_style_label = if parsed.style.is_empty() {
                    fallback_style
                } else {
                    parsed.style
                };
                self.editing_existing = kind == "citation" && !parsed.items.is_empty();
                self.cluster = parsed.items;
                self.suggested_locators.clear();
                self.cited_keys_from_doc = parsed.cited_keys;
                self.annotations_cache.clear();
                self.annotations_loaded = false;
                self.selected_annotations.clear();
                self.ranked_libraries.clear();
                self.item_library_map.clear();
                self.library_rank_loaded = false;
                self.browser_collections.clear();
                self.browser_items.clear();
                self.browser_collection_members.clear();
                self.browser_loaded_library_id = None;
                self.selected_browser_collection_key = None;
                self.library_rank_rev = self.library_rank_rev.wrapping_add(1);
                self.browser_items_rev = self.browser_items_rev.wrapping_add(1);
                self.cached_cite_items_rev = u64::MAX;
                self.cached_cite_items_len = usize::MAX;
                self.cached_cite_matches.clear();
                self.cached_browser_items_rev = u64::MAX;
                self.cached_browser_items_len = usize::MAX;
                self.cached_browser_matches.clear();
                self.preview_signature = None;
                self.preview_text = None;
                {
                    let st = state.read(cx);
                    self.selected_browser_library_id = st.library_id;
                    for item in &self.cluster {
                        if let Some(ref k) = item.key
                            && let Some(page) = st.open_reader_page_label_for_item(k)
                        {
                            let trimmed = page.trim();
                            if !trimmed.is_empty() {
                                self.suggested_locators
                                    .insert(k.clone(), trimmed.to_owned());
                            }
                        }
                    }
                }
                self.active_cluster_idx = if self.cluster.is_empty() {
                    None
                } else {
                    Some(self.cluster.len() - 1)
                };
                self.live_copied_text = None;
                self.universal_copied_flash = None;
                if kind == UNIVERSAL_CITE_DIALOG_KIND {
                    let st = state.read(cx);
                    self.universal_format = st.effective_universal_picker_format();
                    self.universal_latex_command = st.universal_picker_latex_command.clone();
                }
                let ph = self.search_placeholder_for_mode(PickerMode::Citations);
                self.search_input.update(cx, |inp, cx| {
                    inp.set_placeholder(ph, cx);
                    inp.set_text("", cx);
                });
                self.sync_active_item_inputs(cx);
            }
            "prefs" => {
                let parsed = parse_doc_prefs_payload(payload_json, &fallback_style);
                self.selected_style = parsed.style;
                self.selected_locale = parsed.locale;
                self.note_type = parsed.note_type;
                self.field_type = parsed.field_type;
                self.supported_notes = parsed.supported_notes;
                self.delay_citation_updates = parsed.delay_citation_updates;
                self.automatic_journal_abbreviations = parsed.automatic_journal_abbreviations;
                self.is_new_doc = parsed.is_new;
                self.extra_styles = parsed.extra_styles;
                self.search_input.update(cx, |inp, cx| {
                    inp.set_placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntFilterStyles), cx);
                    inp.set_text("", cx);
                });
            }
            "bibliography" => {
                self.bib_entries = parse_bibliography_payload(payload_json);
            }
            _ => {}
        }
    }

    fn sync_active_item_inputs(&mut self, cx: &mut Context<IntegrationDialogView>) {
        let (loc, pre, suf) = self
            .active_cluster_idx
            .and_then(|idx| self.cluster.get(idx))
            .map(|c| (c.locator.clone(), c.prefix.clone(), c.suffix.clone()))
            .unwrap_or_default();
        self.locator_input.update(cx, |inp, cx| inp.set_text(loc, cx));
        self.prefix_input.update(cx, |inp, cx| inp.set_text(pre, cx));
        self.suffix_input.update(cx, |inp, cx| inp.set_text(suf, cx));
    }

    fn select_cluster_item(&mut self, idx: usize, cx: &mut Context<IntegrationDialogView>) {
        if idx < self.cluster.len() {
            self.active_cluster_idx = Some(idx);
            self.sync_active_item_inputs(cx);
        }
    }

    fn search_placeholder_for_mode(&self, mode: PickerMode) -> SharedString {
        zn_ui_theme::tr(match mode {
            PickerMode::Citations => {
                if self.kind == UNIVERSAL_CITE_DIALOG_KIND {
                    zn_i18n::MsgId::IntPhCopyAnywhere
                } else if self.is_note {
                    zn_i18n::MsgId::IntPhSearchNotes
                } else {
                    zn_i18n::MsgId::IntPhSearchLibrary
                }
            }
            PickerMode::Annotations => zn_i18n::MsgId::IntPhFilterAnnots,
            PickerMode::Library => zn_i18n::MsgId::IntPhFilterCollection,
        })
    }

    fn set_picker_mode(
        &mut self,
        mode: PickerMode,
        state: &Entity<AppState>,
        cx: &mut Context<IntegrationDialogView>,
    ) {
        let prev = self.picker_mode;
        if prev == mode {
            return;
        }
        // Automatically convert selected annotation chips when switching from Annotations back to Citations.
        if prev == PickerMode::Annotations
            && mode == PickerMode::Citations
            && !self.selected_annotations.is_empty()
        {
            self.convert_selected_annotations(state, cx);
        }
        self.picker_mode = mode;
        let ph = self.search_placeholder_for_mode(mode);
        self.search_input.update(cx, |inp, cx| {
            inp.set_placeholder(ph, cx);
        });
        match mode {
            PickerMode::Citations => self.ensure_library_rank_loaded(state, cx),
            PickerMode::Annotations => self.ensure_annotations_loaded(state, cx),
            PickerMode::Library => {
                self.ensure_library_rank_loaded(state, cx);
                if let Some(top_lib) = self.ranked_libraries.first()
                    && !self
                        .ranked_libraries
                        .iter()
                        .any(|l| l.library_id == self.selected_browser_library_id)
                {
                    self.selected_browser_library_id = top_lib.library_id;
                    self.selected_browser_collection_key = None;
                    self.browser_loaded_library_id = None;
                }
                self.ensure_library_browser_loaded(state, cx);
            }
        }
    }

    fn suggested_locator_for_active(&self) -> Option<String> {
        let item = self.active_cluster_idx.and_then(|i| self.cluster.get(i))?;
        let key = item.key.as_deref()?;
        self.suggested_locators.get(key).cloned()
    }

    fn apply_suggested_locator_to_active(&mut self, cx: &mut Context<IntegrationDialogView>) {
        let Some(sug) = self.suggested_locator_for_active() else {
            return;
        };
        if let Some(idx) = self.active_cluster_idx
            && let Some(item) = self.cluster.get_mut(idx)
        {
            item.locator = sug.clone();
            if item.label.trim().is_empty() {
                item.label = "page".to_owned();
            }
        }
        self.locator_input
            .update(cx, |inp, cx| inp.set_text(sug, cx));
        self.invalidate_preview_cache();
    }

    fn invalidate_preview_cache(&mut self) {
        self.preview_signature = None;
        self.preview_text = None;
    }

    fn live_preview_cached(&mut self) -> Option<String> {
        if self.cluster.is_empty() {
            self.invalidate_preview_cache();
            return None;
        }
        let sig = cluster_preview_signature(&self.cluster, &self.citation_style_label);
        if self.preview_signature.as_deref() != Some(sig.as_str()) {
            let formatted = format_live_citation_preview(&self.cluster, &self.citation_style_label);
            self.preview_signature = Some(sig);
            self.preview_text = Some(formatted);
        }
        self.preview_text.clone()
    }

    fn add_library_item_with_state(
        &mut self,
        item: &ItemSummary,
        state: &Entity<AppState>,
        cx: &mut Context<IntegrationDialogView>,
    ) {
        let open_page = state.read(cx).open_reader_page_label_for_item(&item.key);
        self.add_library_item_with_page(item, open_page.as_deref(), cx);
        self.refresh_library_rank_counts(state, cx);
    }

    fn add_library_item_with_page(
        &mut self,
        item: &ItemSummary,
        open_page: Option<&str>,
        cx: &mut Context<IntegrationDialogView>,
    ) {
        if let Some(existing_pos) = self
            .cluster
            .iter()
            .position(|c| c.key.as_deref() == Some(item.key.as_str()))
        {
            if let Some(existing) = self.cluster.get_mut(existing_pos) {
                apply_suggested_locator(existing, open_page, &mut self.suggested_locators);
            }
            self.select_cluster_item(existing_pos, cx);
            return;
        }
        let mut cluster_item = ClusterItem {
            key: Some(item.key.clone()),
            existing_idx: None,
            title: item.title.clone(),
            creators: item.creators_summary.clone(),
            year: item.year.map(|y| y.to_string()).unwrap_or_default(),
            citation_key: item_citation_key(item),
            locator: String::new(),
            label: "page".to_owned(),
            prefix: String::new(),
            suffix: String::new(),
            suppress_author: false,
            author_only: false,
        };
        apply_suggested_locator(&mut cluster_item, open_page, &mut self.suggested_locators);
        self.cluster.push(cluster_item);
        self.active_cluster_idx = Some(self.cluster.len() - 1);
        self.invalidate_preview_cache();
        self.sync_active_item_inputs(cx);
    }

    #[allow(dead_code)]
    fn add_library_item(&mut self, item: &ItemSummary, cx: &mut Context<IntegrationDialogView>) {
        self.add_library_item_with_page(item, None, cx);
    }

    fn toggle_annotation(&mut self, ann: &AnnotationEntry) {
        if let Some(pos) = self
            .selected_annotations
            .iter()
            .position(|a| a.key == ann.key)
        {
            self.selected_annotations.remove(pos);
        } else {
            self.selected_annotations.push(ann.clone());
        }
    }

    fn remove_selected_annotation(&mut self, idx: usize) {
        if idx < self.selected_annotations.len() {
            self.selected_annotations.remove(idx);
        }
    }

    fn convert_selected_annotations(
        &mut self,
        state: &Entity<AppState>,
        cx: &mut Context<IntegrationDialogView>,
    ) {
        if self.selected_annotations.is_empty() {
            return;
        }
        let anns = std::mem::take(&mut self.selected_annotations);
        let _ = convert_annotations_to_cluster(&mut self.cluster, &anns);
        {
            let st = state.read(cx);
            for item in &self.cluster {
                if let Some(ref k) = item.key
                    && let Some(page) = st.open_reader_page_label_for_item(k)
                {
                    let trimmed = page.trim();
                    if !trimmed.is_empty() {
                        self.suggested_locators
                            .insert(k.clone(), trimmed.to_owned());
                    }
                }
            }
        }
        self.active_cluster_idx = if self.cluster.is_empty() {
            None
        } else {
            Some(self.cluster.len() - 1)
        };
        self.invalidate_preview_cache();
        self.sync_active_item_inputs(cx);
        self.refresh_library_rank_counts(state, cx);
        if self.is_universal() {
            self.sync_universal_cluster(state, cx);
        }
    }

    fn ensure_annotations_loaded(&mut self, state: &Entity<AppState>, cx: &App) {
        if self.annotations_loaded {
            return;
        }
        self.annotations_loaded = true;
        let st = state.read(cx);
        self.annotations_cache = query_library_annotations(st);
    }

    fn ensure_library_rank_loaded(&mut self, state: &Entity<AppState>, cx: &App) {
        if self.library_rank_loaded {
            return;
        }
        self.library_rank_loaded = true;
        let st = state.read(cx);
        let mut map = HashMap::new();
        if let Ok(rows) = st.db().query_rows(
            "SELECT key, library_id FROM items WHERE parent_key IS NULL AND deleted = 0",
            &[],
        ) {
            for r in rows {
                if let (Some(k), Some(lib_id)) = (r.get_str("key"), r.get_i64("library_id")) {
                    map.insert(k.to_owned(), lib_id);
                }
            }
        }
        self.item_library_map = map;
        self.ranked_libraries = compute_ranked_libraries(
            st,
            &self.item_library_map,
            &self.cited_keys_from_doc,
            &self.cluster,
        );
        self.library_rank_rev = self.library_rank_rev.wrapping_add(1);
    }

    fn refresh_library_rank_counts(&mut self, state: &Entity<AppState>, cx: &App) {
        if !self.library_rank_loaded {
            self.ensure_library_rank_loaded(state, cx);
            return;
        }
        let st = state.read(cx);
        self.ranked_libraries = compute_ranked_libraries(
            st,
            &self.item_library_map,
            &self.cited_keys_from_doc,
            &self.cluster,
        );
        self.library_rank_rev = self.library_rank_rev.wrapping_add(1);
    }

    fn ensure_library_browser_loaded(&mut self, state: &Entity<AppState>, cx: &App) {
        let lib_id = self.selected_browser_library_id;
        if self.browser_loaded_library_id == Some(lib_id) {
            return;
        }
        self.browser_loaded_library_id = Some(lib_id);
        let st = state.read(cx);
        let (collections, members, items) =
            query_library_browser_data(st, lib_id, self.is_note);
        self.browser_collections = collections;
        self.browser_collection_members = members;
        self.browser_items = items;
        self.browser_items_rev = self.browser_items_rev.wrapping_add(1);
    }

    fn remove_cluster_item(&mut self, idx: usize, cx: &mut Context<IntegrationDialogView>) {
        if idx >= self.cluster.len() {
            return;
        }
        self.cluster.remove(idx);
        self.active_cluster_idx = if self.cluster.is_empty() {
            None
        } else {
            Some(idx.min(self.cluster.len() - 1))
        };
        self.invalidate_preview_cache();
        self.sync_active_item_inputs(cx);
    }

    pub(crate) fn clear_selection_and_query(&mut self, cx: &mut Context<IntegrationDialogView>) {
        self.cluster.clear();
        self.active_cluster_idx = None;
        self.selected_annotations.clear();
        self.suggested_locators.clear();
        self.invalidate_preview_cache();
        self.live_copied_text = None;
        self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.sync_active_item_inputs(cx);
    }

    pub(crate) fn sync_universal_cluster(
        &mut self,
        state: &Entity<AppState>,
        cx: &mut Context<IntegrationDialogView>,
    ) {
        if !self.is_universal() {
            return;
        }
        if self.cluster.is_empty() {
            self.live_copied_text = None;
            return;
        }
        let items = self.to_universal_items();
        let format = self.universal_format;
        match state.update(cx, |st, cx| {
            st.sync_universal_cluster_to_clipboard(&items, format, cx)
        }) {
            Ok(output) => {
                self.live_copied_text = Some(output.plain);
            }
            Err(_) => {
                self.live_copied_text = None;
            }
        }
    }

    /// Directly insert the active Universal cluster into the previously focused writing app:
    /// ensures the cluster is formatted & copied, hides/clears the picker, and dispatches a
    /// delayed OS paste keystroke via `AppState::trigger_system_paste_async`.
    pub(crate) fn insert_universal(
        &mut self,
        state: &Entity<AppState>,
        cx: &mut Context<IntegrationDialogView>,
    ) {
        if !self.is_universal() || self.cluster.is_empty() {
            return;
        }
        let id = self.dialog_id.clone();
        let items = self.to_universal_items();
        let format = self.universal_format;
        let pinned = state.read(cx).universal_picker_pinned;
        match state.update(cx, |st, cx| {
            st.sync_universal_cluster_to_clipboard(&items, format, cx)
        }) {
            Ok(output) => {
                self.universal_copied_flash = Some(truncate_chars(&output.plain, 72));
                self.universal_copied_flash_seq = self.universal_copied_flash_seq.wrapping_add(1);
                let flash_seq = self.universal_copied_flash_seq;
                self.clear_selection_and_query(cx);
                if pinned {
                    state.update(cx, |st, cx| {
                        st.trigger_system_paste_async(120, cx);
                    });
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(1600))
                            .await;
                        let _ = cx.update(|cx| {
                            let _ = this.update(cx, |view, cx| {
                                if view.integration_dialog.universal_copied_flash_seq == flash_seq {
                                    view.integration_dialog.universal_copied_flash = None;
                                    cx.notify();
                                }
                            });
                        });
                    })
                    .detach();
                } else {
                    state.update(cx, |st, cx| {
                        if !id.is_empty() {
                            st.answer_integration_dialog(&id, "", None, cx);
                        } else {
                            st.open_dialog = None;
                            cx.notify();
                        }
                        st.trigger_system_paste_async(120, cx);
                    });
                    cx.notify();
                }
            }
            Err(err) => {
                state.update(cx, |st, cx| {
                    st.toast(
                        zn_ui_theme::tr(zn_i18n::MsgId::CiteToastInsertFailed),
                        Some(err.to_string()),
                        zn_ui_state::ToastKind::Error,
                        cx,
                    );
                });
            }
        }
    }

    /// Submit the active integration dialog response to `AppState::answer_integration_dialog`.
    pub(crate) fn submit(
        &mut self,
        state: &Entity<AppState>,
        cx: &mut Context<IntegrationDialogView>,
    ) {
        let id = self.dialog_id.clone();
        let secret = self.secret.clone();
        if id.is_empty() {
            return;
        }

        if self.is_universal() {
            if self.cluster.is_empty() {
                return;
            }
            let items = self.to_universal_items();
            let format = self.universal_format;
            let pinned = state.read(cx).universal_picker_pinned;
            let res = state.update(cx, |st, cx| {
                st.format_and_copy_universal_citation(&items, format, cx)
            });
            match res {
                Ok(output) => {
                    self.universal_copied_flash = Some(truncate_chars(&output.plain, 72));
                    self.universal_copied_flash_seq =
                        self.universal_copied_flash_seq.wrapping_add(1);
                    let flash_seq = self.universal_copied_flash_seq;
                    if pinned {
                        self.clear_selection_and_query(cx);
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(1600))
                                .await;
                            let _ = cx.update(|cx| {
                                let _ = this.update(cx, |view, cx| {
                                    if view.integration_dialog.universal_copied_flash_seq
                                        == flash_seq
                                    {
                                        view.integration_dialog.universal_copied_flash = None;
                                        cx.notify();
                                    }
                                });
                            });
                        })
                        .detach();
                    } else {
                        cx.notify();
                        let state_close = state.clone();
                        let close_id = id.clone();
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(320))
                                .await;
                            let _ = cx.update(|cx| {
                                if !state_close.read(cx).universal_picker_pinned {
                                    state_close.update(cx, |st, cx| {
                                        st.answer_integration_dialog(&close_id, "", None, cx);
                                    });
                                }
                                let _ = this.update(cx, |view, cx| {
                                    if view.integration_dialog.universal_copied_flash_seq
                                        == flash_seq
                                    {
                                        view.integration_dialog.universal_copied_flash = None;
                                        cx.notify();
                                    }
                                });
                            });
                        })
                        .detach();
                    }
                }
                Err(err) => {
                    state.update(cx, |st, cx| {
                        st.toast(
                            zn_ui_theme::tr(zn_i18n::MsgId::CiteToastCopyFailed),
                            Some(err.to_string()),
                            zn_ui_state::ToastKind::Error,
                            cx,
                        );
                    });
                }
            }
            return;
        }

        let json_str = match self.kind.as_str() {
            "citation" => {
                if self.cluster.is_empty() {
                    return;
                }
                build_citation_choice_json(&self.cluster, self.unsorted)
            }
            "prefs" => {
                if self.selected_style.trim().is_empty() {
                    return;
                }
                build_doc_prefs_choice_json(
                    &self.selected_style,
                    &self.selected_locale,
                    self.note_type,
                    &self.field_type,
                    self.delay_citation_updates,
                    self.automatic_journal_abbreviations,
                )
            }
            "bibliography" => build_bibliography_choice_json(&self.bib_entries),
            _ => return,
        };

        state.update(cx, |st, cx| {
            let val = json_str.parse().ok();
            st.answer_integration_dialog(&id, &secret, val, cx);
        });
    }
}

impl IntegrationDialogView {
    pub(crate) fn render_integration_dialog(
        &mut self,
        id: &str,
        _secret: &str,
        kind: &str,
        _payload_json: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match kind {
            "citation" | UNIVERSAL_CITE_DIALOG_KIND => {
                self.render_integration_citation(id, theme, cx)
            }
            "prefs" => self.render_integration_prefs(theme, cx),
            "bibliography" => self.render_integration_bibliography(theme, cx),
            _ => self.render_integration_unknown(kind, theme, cx),
        }
    }

    fn render_integration_citation(
        &mut self,
        _id: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_universal = self.integration_dialog.is_universal();
        let settings_open = is_universal && self.settings_open;
        let universal_pinned = self.state.read(cx).universal_picker_pinned;
        let title = if is_universal {
            zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteManager)
        } else if self.integration_dialog.is_note {
            zn_ui_theme::tr(zn_i18n::MsgId::IntTitleInsertNote)
        } else if self.integration_dialog.editing_existing {
            zn_ui_theme::tr(zn_i18n::MsgId::IntTitleEditCitation)
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::IntTitleAddCitation)
        };

        let header_el: AnyElement = if is_universal {
            let btn_hover = with_alpha(theme.primary, 0.08);
            let close_hover = with_alpha(theme.foreground, 0.08);
            let pin_bg = if universal_pinned {
                theme.primary_soft
            } else {
                theme.card_surface_bg()
            };
            let pin_border = if universal_pinned {
                theme.primary_line
            } else {
                theme.border
            };
            let pin_fg = if universal_pinned {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };
            let pin_icon_fg = if universal_pinned {
                theme.primary_deep
            } else {
                theme.muted_foreground
            };
            let gear_bg = if settings_open {
                theme.primary_soft
            } else {
                theme.card_surface_bg()
            };
            let gear_border = if settings_open {
                theme.primary_line
            } else {
                theme.border
            };
            let gear_icon_fg = if settings_open {
                theme.primary_deep
            } else {
                theme.muted_foreground
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .child(
                    div()
                        .font_family(theme.font_title.clone())
                        .text_size(px(15. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.popover_foreground)
                        .child(SharedString::from(title)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("cite-picker-refresh-clipboard-btn")
                                .debug_selector(|| "cite-picker-refresh-clipboard-btn".into())
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .h(px(crate::grow(theme.scale, 26.)))
                                .px(px(8.))
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.card_surface_bg())
                                .cursor_pointer()
                                .hover(move |s| s.bg(btn_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.refresh_clipboard_citations_async(None, cx);
                                    });
                                    cx.notify();
                                }))
                                .child(icon("refresh-cw", 12.5, theme.muted_foreground))
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .whitespace_nowrap()
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntRefreshClipboard)),
                                ),
                        )
                        .child(
                            div()
                                .id("cite-picker-pin-btn")
                                .debug_selector(|| "cite-picker-pin-btn".into())
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .h(px(crate::grow(theme.scale, 26.)))
                                .px(px(8.))
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(pin_border)
                                .bg(pin_bg)
                                .cursor_pointer()
                                .when(!universal_pinned, |d| d.hover(move |s| s.bg(btn_hover)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        let next = !st.universal_picker_pinned;
                                        st.set_universal_picker_pinned(next, cx);
                                    });
                                    cx.notify();
                                }))
                                .child(icon("pin", 13., pin_icon_fg))
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(if universal_pinned {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(pin_fg)
                                        .whitespace_nowrap()
                                        .child(if universal_pinned {
                        zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuPinned)
                    } else {
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeCitePin)
                    }),
                                ),
                        )
                        .child(
                            div()
                                .id("cite-picker-edge-sidebar-btn")
                                .debug_selector(|| "cite-picker-edge-sidebar-btn".into())
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .h(px(crate::grow(theme.scale, 26.)))
                                .px(px(8.))
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.card_surface_bg())
                                .cursor_pointer()
                                .hover(move |s| s.bg(btn_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.set_universal_picker_edge_tab_enabled(true, cx);
                                        st.set_edge_cite_sidebar_open(true, cx);
                                        if let Some(ActiveDialog::IntegrationDialog(pending)) =
                                            st.open_dialog.clone()
                                        {
                                            st.answer_integration_dialog(
                                                &pending.id,
                                                &pending.secret,
                                                None,
                                                cx,
                                            );
                                        } else {
                                            st.open_dialog = None;
                                            cx.notify();
                                        }
                                    });
                                }))
                                .child(icon("panel-right", 13., theme.muted_foreground))
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.secondary_foreground)
                                        .whitespace_nowrap()
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntDock)),
                                ),
                        )
                        .child(
                            div()
                                .id("cite-picker-settings-btn")
                                .debug_selector(|| "cite-picker-settings-btn".into())
                                .tooltip(cite_settings_tooltip(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteManagerSettingsTip)))
                                .flex()
                                .size(px(26.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_md))
                                .border_1()
                                .border_color(gear_border)
                                .bg(gear_bg)
                                .cursor_pointer()
                                .when(!settings_open, |d| d.hover(move |s| s.bg(btn_hover)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_settings(cx);
                                }))
                                .child(icon("settings", 13., gear_icon_fg)),
                        )
                        .child(
                            div()
                                .id("cite-picker-close-btn")
                                .debug_selector(|| "cite-picker-close-btn".into())
                                .flex()
                                .size(px(26.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_md))
                                .cursor_pointer()
                                .hover(move |s| s.bg(close_hover))
                                .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx)))
                                .child(icon("x", 13., theme.muted_foreground)),
                        ),
                )
                .into_any_element()
        } else {
            dialog_title(title, theme).into_any_element()
        };

        if settings_open {
            let view = cx.entity();
            let settings_panel = render_standalone_cite_settings(
                "cite-picker",
                &self.state,
                &mut self.style_picker,
                &self.settings_scroll,
                |this: &mut Self| &mut this.style_picker,
                Self::on_cite_style_changed,
                theme,
                move |_window, cx| {
                    view.update(cx, |this, cx| {
                        this.settings_open = false;
                        this.needs_input_focus = true;
                        cx.notify();
                    });
                },
                cx,
            );
            let mut wrap = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .w_full()
                .when(self.standalone, |d| d.flex_1().min_h_0())
                .when(!self.standalone, |d| d.max_h(px(520.)))
                .child(header_el)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.border_soft)
                        .child(settings_panel),
                );
            if !self.standalone {
                wrap = wrap
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                        if ev.keystroke.key == "escape" {
                            this.handle_escape(cx);
                            cx.stop_propagation();
                        }
                    }));
            }
            return wrap.into_any_element();
        }

        let query = self
            .integration_dialog
            .search_input
            .read(cx)
            .text()
            .to_owned();
        let state_ref = self.state.clone();
        self.integration_dialog
            .ensure_library_rank_loaded(&state_ref, cx);
        let mode = self.integration_dialog.picker_mode;
        match mode {
            PickerMode::Annotations => {
                self.integration_dialog
                    .ensure_annotations_loaded(&state_ref, cx);
            }
            PickerMode::Library => {
                self.integration_dialog
                    .ensure_library_browser_loaded(&state_ref, cx);
            }
            PickerMode::Citations => {}
        }
        let notes_only = self.integration_dialog.is_note;
        if mode == PickerMode::Citations {
            let st = self.state.read(cx);
            let items_rev = st.list_rows_revision();
            let items_len = st.items.len();
            let rank_rev = self.integration_dialog.library_rank_rev;
            if self.integration_dialog.cached_cite_items_rev != items_rev
                || self.integration_dialog.cached_cite_items_len != items_len
                || self.integration_dialog.cached_cite_notes_only != notes_only
                || self.integration_dialog.cached_cite_rank_rev != rank_rev
                || self.integration_dialog.cached_cite_query != query
            {
                let filtered = filter_library_items(&st.items, &query, notes_only);
                self.integration_dialog.cached_cite_matches = prioritize_items_by_library_rank(
                    &filtered,
                    &self.integration_dialog.ranked_libraries,
                    &self.integration_dialog.item_library_map,
                )
                .into_iter()
                .cloned()
                .collect();
                self.integration_dialog.cached_cite_query.clone_from(&query);
                self.integration_dialog.cached_cite_items_rev = items_rev;
                self.integration_dialog.cached_cite_items_len = items_len;
                self.integration_dialog.cached_cite_notes_only = notes_only;
                self.integration_dialog.cached_cite_rank_rev = rank_rev;
            }
        }

        let subtitle = if is_universal {
            let style = if self.integration_dialog.citation_style_label.is_empty() {
                "APA"
            } else {
                self.integration_dialog.citation_style_label.as_str()
            };
            universal_format_line(
                self.integration_dialog.universal_format,
                self.state.read(cx).universal_picker_app_name(),
                style,
            )
        } else if self.integration_dialog.citation_style_label.is_empty() {
            zn_ui_theme::tr(zn_i18n::MsgId::IntSubtitleClickAdd).to_string()
        } else {
            zn_ui_theme::tf(
                zn_i18n::MsgId::IntSubtitleCiteStyle,
                &[(
                    "style",
                    zn_i18n::Arg::Text(&self.integration_dialog.citation_style_label),
                )],
            )
            .to_string()
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .when(self.standalone, |d| d.flex_1().min_h_0())
            .child(header_el)
            .child(dialog_description(&subtitle, theme));

        // Universal mode: compact segmented output-format pill bar (Alt+1..6 or Tab)
        if is_universal {
            let active_fmt = self.integration_dialog.universal_format;
            let pill_hover = with_alpha(theme.primary, 0.08);
            let mut pills = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .w_full()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.muted)
                .p(px(3.));
            for (idx, fmt) in UniversalCiteFormat::ALL.iter().copied().enumerate() {
                let is_sel = fmt == active_fmt;
                pills = pills.child(
                    div()
                        .id(("universal-format-pill", idx))
                        .debug_selector(move || format!("universal-format-pill-{idx}"))
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap(px(4.))
                        .h(px(crate::grow(theme.scale, 26.)))
                        .px(px(8.))
                        .rounded(px(theme.radius_md))
                        .cursor_pointer()
                        .when(is_sel, |d| {
                            d.bg(theme.background)
                                .border_1()
                                .border_color(theme.primary_line)
                        })
                        .when(!is_sel, |d| d.hover(move |s| s.bg(pill_hover)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_universal_format(fmt, cx);
                            let fh = this.input_focus_handle(cx);
                            window.focus(&fh, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(if is_sel {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_sel {
                                    theme.primary_deep
                                } else {
                                    theme.secondary_foreground
                                })
                                .whitespace_nowrap()
                                .child(zn_ui_state::universal_cite_format_label(fmt).to_string()),
                        )
                        .child(
                            div()
                                .text_size(px(10. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(SharedString::from(format!(
                                    "{}+{}",
                                    alt_key_name(),
                                    fmt.shortcut_digit()
                                ))),
                        ),
                );
            }
            col = col.child(pills);

            if let Some(ref copied_preview) = self.integration_dialog.universal_copied_flash {
                col = col.child(
                    div()
                        .debug_selector(|| "universal-copied-flash".into())
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .w_full()
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.primary_line)
                        .bg(theme.primary_soft)
                        .px(px(10.))
                        .py(px(7.))
                        .child(icon("check", 14., theme.primary_deep))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .child(zn_ui_theme::tf(
                        zn_i18n::MsgId::ChromeCiteCopiedPreview,
                        &[("preview", zn_i18n::Arg::Text(&copied_preview))],
                    )),
                        ),
                );
            }
        }

        // Compact picker mode segmented bar: Citations | Annotations | Library
        {
            let active_mode = self.integration_dialog.picker_mode;
            let ann_sel_count = self.integration_dialog.selected_annotations.len();
            let mode_hover = with_alpha(theme.primary, 0.08);
            let tabs: &[(PickerMode, zn_i18n::MsgId, &str, &str)] = &[
                (
                    PickerMode::Citations,
                    zn_i18n::MsgId::FirstRunStepCitations,
                    "quote",
                    "integration-mode-citations",
                ),
                (
                    PickerMode::Annotations,
                    zn_i18n::MsgId::ReaderTabAnnotations,
                    "highlighter",
                    "integration-mode-annotations",
                ),
                (
                    PickerMode::Library,
                    zn_i18n::MsgId::TabLibrary,
                    "library",
                    "integration-mode-library",
                ),
            ];
            let mut mode_bar = div()
                .flex()
                .items_center()
                .gap(px(2.))
                .w_full()
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.muted)
                .p(px(2.));
            for &(tab_mode, tab_label, tab_icon, tab_id) in tabs {
                let is_sel = active_mode == tab_mode;
                let badge_count = if tab_mode == PickerMode::Annotations && ann_sel_count > 0 {
                    Some(ann_sel_count)
                } else {
                    None
                };
                let mut tab_el = div()
                    .id(tab_id)
                    .debug_selector(move || tab_id.to_owned())
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .h(px(crate::grow(theme.scale, 24.)))
                    .px(px(8.))
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .when(is_sel, |d| {
                        d.bg(theme.background)
                            .border_1()
                            .border_color(theme.primary_line)
                    })
                    .when(!is_sel, |d| d.hover(move |s| s.bg(mode_hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let state = this.state.clone();
                        this.integration_dialog
                            .set_picker_mode(tab_mode, &state, cx);
                        cx.notify();
                    }))
                    .child(icon(
                        tab_icon,
                        12.,
                        if is_sel {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if is_sel {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_sel {
                                theme.primary_deep
                            } else {
                                theme.secondary_foreground
                            })
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(tab_label)),
                    );
                if let Some(n) = badge_count {
                    tab_el = tab_el.child(
                        div()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(theme.primary_soft)
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary_deep)
                            .child(SharedString::from(n.to_string())),
                    );
                }
                mode_bar = mode_bar.child(tab_el);
            }
            col = col.child(mode_bar);
        }

        // Selected citation cluster chips (Citations & Library modes, or when already populated)
        if mode != PickerMode::Annotations && !self.integration_dialog.cluster.is_empty() {
            let active_idx = self.integration_dialog.active_cluster_idx;
            let chip_close_hover = with_alpha(theme.foreground, 0.08);
            let mut chips = div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .w_full()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.muted)
                .p(px(6.));
            for (idx, item) in self.integration_dialog.cluster.iter().enumerate() {
                let is_active = active_idx == Some(idx);
                let chip_bg = if is_active {
                    theme.primary_tint
                } else {
                    theme.background
                };
                let chip_border = if is_active {
                    theme.primary_line
                } else {
                    theme.border
                };
                let chip_fg = if is_active {
                    theme.primary_deep
                } else {
                    theme.foreground
                };
                chips = chips.child(
                    div()
                        .id(("integration-chip", idx))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(crate::grow(theme.scale, 26.)))
                        .pl(px(8.))
                        .pr(px(4.))
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(chip_border)
                        .bg(chip_bg)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.integration_dialog.select_cluster_item(idx, cx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .max_w(px(crate::grow(theme.scale, 220.)))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(chip_fg)
                                .child(SharedString::from(item.chip_label())),
                        )
                        .child(
                            div()
                                .id(("integration-chip-remove", idx))
                                .flex()
                                .size(px(18.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_sm))
                                .cursor_pointer()
                                .hover(move |s| s.bg(chip_close_hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.integration_dialog.remove_cluster_item(idx, cx);
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .refresh_library_rank_counts(&state, cx);
                                    if this.integration_dialog.is_universal() {
                                        this.integration_dialog.sync_universal_cluster(&state, cx);
                                    }
                                    cx.notify();
                                }))
                                .child(icon("x", 11., theme.muted_foreground)),
                        ),
                );
            }
            col = col.child(chips);
        }

        // Selected annotation chips strip + "Convert to Citations" button (Annotations mode)
        if mode == PickerMode::Annotations && !self.integration_dialog.selected_annotations.is_empty()
        {
            let chip_close_hover = with_alpha(theme.foreground, 0.08);
            let mut ann_chips = div().flex().flex_wrap().gap(px(5.)).flex_1().min_w_0();
            for (idx, ann) in self
                .integration_dialog
                .selected_annotations
                .iter()
                .enumerate()
            {
                let dot_color = parse_hex_color(&ann.color).unwrap_or(theme.primary);
                let quote_short = truncate_chars(&ann.snippet(), 28);
                let page_suffix = if !ann.page_label.trim().is_empty() {
                    format!(" · p. {}", ann.page_label.trim())
                } else {
                    String::new()
                };
                ann_chips = ann_chips.child(
                    div()
                        .id(("integration-ann-chip", idx))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .h(px(crate::grow(theme.scale, 24.)))
                        .pl(px(7.))
                        .pr(px(3.))
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .child(
                            div()
                                .flex_none()
                                .size(px(7.))
                                .rounded_full()
                                .bg(dot_color),
                        )
                        .child(
                            div()
                                .max_w(px(crate::grow(theme.scale, 200.)))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.foreground)
                                .child(SharedString::from(format!("{quote_short}{page_suffix}"))),
                        )
                        .child(
                            div()
                                .id(("integration-ann-chip-remove", idx))
                                .flex()
                                .size(px(16.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_sm))
                                .cursor_pointer()
                                .hover(move |s| s.bg(chip_close_hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.integration_dialog.remove_selected_annotation(idx);
                                    cx.notify();
                                }))
                                .child(icon("x", 10.5, theme.muted_foreground)),
                        ),
                );
            }
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.muted)
                    .p(px(6.))
                    .child(ann_chips)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(zn_ui_theme::tr_plural(
                                        zn_i18n::MsgId::IntAnnotsSelectedGroup,
                                        self.integration_dialog.selected_annotations.len() as u64,
                                        &[(
                                            "count",
                                            zn_i18n::Arg::Int(
                                                self.integration_dialog.selected_annotations.len()
                                                    as i64,
                                            ),
                                        )],
                                    )),
                            )
                            .child(
                                button(
                                    "integration-convert-annotations-btn",
                                    zn_ui_theme::tr(zn_i18n::MsgId::ChromeConvertToCitations),
                                    Some("arrow-right"),
                                    ButtonVariant::Primary,
                                    24.,
                                    theme,
                                )
                                .debug_selector(|| "integration-convert-annotations-btn".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .convert_selected_annotations(&state, cx);
                                    this.integration_dialog.set_picker_mode(
                                        PickerMode::Citations,
                                        &state,
                                        cx,
                                    );
                                    cx.notify();
                                })),
                            ),
                    ),
            );
        }

        // Search box
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(div().flex_1().child(self.integration_dialog.search_input.clone())),
        );

        let hover_bg = with_alpha(theme.primary, 0.08);
        match mode {
            PickerMode::Citations => {
                // Subtle library cited-count priority pills when multiple libraries exist and any has citations.
                let any_cited = self
                    .integration_dialog
                    .ranked_libraries
                    .iter()
                    .any(|l| l.cited_count > 0);
                if any_cited && self.integration_dialog.ranked_libraries.len() > 1 {
                    let mut lib_pills = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.))
                        .w_full();
                    for (idx, lib) in self
                        .integration_dialog
                        .ranked_libraries
                        .iter()
                        .take(5)
                        .enumerate()
                    {
                        let target_lib_id = lib.library_id;
                        let lib_name = lib.name.clone();
                        let cited_n = lib.cited_count;
                        lib_pills = lib_pills.child(
                            div()
                                .id(("integration-lib-priority-pill", idx))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .h(px(crate::grow(theme.scale, 20.)))
                                .px(px(6.))
                                .rounded_full()
                                .border_1()
                                .border_color(if cited_n > 0 {
                                    theme.primary_line
                                } else {
                                    theme.border_soft
                                })
                                .bg(if cited_n > 0 {
                                    theme.primary_soft
                                } else {
                                    theme.muted
                                })
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let state = this.state.clone();
                                    this.integration_dialog.selected_browser_library_id =
                                        target_lib_id;
                                    this.integration_dialog.selected_browser_collection_key = None;
                                    this.integration_dialog.browser_loaded_library_id = None;
                                    this.integration_dialog.set_picker_mode(
                                        PickerMode::Library,
                                        &state,
                                        cx,
                                    );
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_size(px(10.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if cited_n > 0 {
                                            theme.primary_deep
                                        } else {
                                            theme.secondary_foreground
                                        })
                                        .whitespace_nowrap()
                                        .child(SharedString::from(truncate_chars(&lib_name, 18))),
                                )
                                .when(cited_n > 0, |d| {
                                    d.child(
                                        div()
                                            .text_size(px(10. * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.primary_deep)
                                            .child(SharedString::from(cited_n.to_string())),
                                    )
                                }),
                        );
                    }
                    col = col.child(lib_pills);
                }

                // Library matches list (up to 40); flex-grows to fill compact floating window cleanly.
                let mut list = div()
                    .id("integration-citation-results")
                    .occlude()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(2.))
                    .when(self.standalone, |d| d.flex_1().min_h(px(110.)))
                    .when(!self.standalone, |d| d.max_h(px(210.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.results_scroll)
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.border)
                    .bg(with_alpha(
                        theme.background,
                        if self.standalone { 0.78 } else { 1.0 },
                    ))
                    .p(px(4.))
                    .pr(px(10.));

                if self.integration_dialog.cached_cite_matches.is_empty() {
                    list = list.child(
                        div()
                            .px(px(10.))
                            .py(px(18.))
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(if query.trim().is_empty() {
                                zn_ui_theme::tr(zn_i18n::MsgId::CiteEmptyLibView)
                            } else {
                                zn_ui_theme::tr(zn_i18n::MsgId::CiteEmptyMatching)
                            }),
                    );
                } else {
                    for (idx, item) in self
                        .integration_dialog
                        .cached_cite_matches
                        .iter()
                        .enumerate()
                    {
                        let already_added = self
                            .integration_dialog
                            .cluster
                            .iter()
                            .any(|c| c.key.as_deref() == Some(item.key.as_str()));
                        let mut meta_parts = Vec::new();
                        if !item.creators_summary.trim().is_empty() {
                            meta_parts.push(item.creators_summary.trim().to_owned());
                        }
                        if let Some(y) = item.year {
                            meta_parts.push(y.to_string());
                        }
                        if let Some(ck) = item_citation_key(item) {
                            meta_parts.push(format!("@{ck}"));
                        }
                        let meta_line = meta_parts.join(" · ");
                        let item_clone = item.clone();
                        let row_title = if item.title.trim().is_empty() {
                            "(Untitled)".to_owned()
                        } else {
                            item.title.clone()
                        };

                        list = list.child(
                            div()
                                .id(("integration-result", idx))
                                .debug_selector(move || format!("integration-result-{idx}"))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .px(px(8.))
                                .py(px(6.))
                                .rounded(px(theme.radius_md))
                                .cursor_pointer()
                                .when(already_added, |d| d.bg(theme.primary_soft))
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .add_library_item_with_state(&item_clone, &state, cx);
                                    if this.integration_dialog.is_universal() {
                                        this.integration_dialog
                                            .sync_universal_cluster(&state, cx);
                                    }
                                    cx.notify();
                                }))
                                .child(icon(
                                    item_type_icon(&item.item_type),
                                    14.,
                                    if already_added {
                                        theme.primary_deep
                                    } else {
                                        theme.muted_foreground
                                    },
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(1.))
                                        .child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(12.5 * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.popover_foreground)
                                                .child(SharedString::from(row_title)),
                                        )
                                        .when(!meta_line.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(11. * theme.scale))
                                                    .text_color(theme.muted_foreground)
                                                    .child(SharedString::from(meta_line)),
                                            )
                                        }),
                                )
                                .when(already_added, |d| {
                                    d.child(icon("check", 13., theme.primary_deep))
                                }),
                        );
                    }
                }
                let mut list_wrap = div()
                    .relative()
                    .flex()
                    .flex_col()
                    .w_full()
                    .when(self.standalone, |d| d.flex_1().min_h(px(110.)))
                    .overflow_hidden()
                    .child(list);
                if let Some(thumb) = scroll_thumb_overlay(&self.results_scroll, theme) {
                    list_wrap = list_wrap.child(thumb);
                }
                col = col.child(list_wrap);
            }
            PickerMode::Annotations => {
                let filtered_anns: Vec<AnnotationEntry> =
                    filter_annotations(&self.integration_dialog.annotations_cache, &query)
                        .into_iter()
                        .cloned()
                        .collect();
                let mut list = div()
                    .id("integration-annotation-results")
                    .occlude()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(2.))
                    .when(self.standalone, |d| d.flex_1().min_h(px(120.)))
                    .when(!self.standalone, |d| d.max_h(px(220.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.results_scroll)
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.border)
                    .bg(with_alpha(
                        theme.background,
                        if self.standalone { 0.78 } else { 1.0 },
                    ))
                    .p(px(4.))
                    .pr(px(10.));

                if filtered_anns.is_empty() {
                    list = list.child(
                        div()
                            .px(px(10.))
                            .py(px(18.))
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(if query.trim().is_empty() {
                                zn_ui_theme::tr(zn_i18n::MsgId::IntEmptyNoPdfAnnots)
                            } else {
                                zn_ui_theme::tr(zn_i18n::MsgId::IntEmptyNoMatchAnnots)
                            }),
                    );
                } else {
                    for (idx, ann) in filtered_anns.iter().enumerate() {
                        let is_selected = self
                            .integration_dialog
                            .selected_annotations
                            .iter()
                            .any(|s| s.key == ann.key);
                        let dot_color = parse_hex_color(&ann.color).unwrap_or(theme.primary);
                        let quote_text = truncate_chars(&ann.snippet(), 120);
                        let mut meta_parts = Vec::new();
                        if !ann.item_creators.trim().is_empty() {
                            meta_parts.push(first_creator_short(&ann.item_creators));
                        }
                        if let Some(y) = ann.item_year {
                            meta_parts.push(y.to_string());
                        }
                        meta_parts.push(truncate_chars(ann.display_item_title(), 42));
                        let meta_line = meta_parts.join(" · ");
                        let page_label = ann.page_label.trim().to_owned();
                        let ann_clone = ann.clone();

                        list = list.child(
                            div()
                                .id(("integration-ann-result", idx))
                                .debug_selector(move || format!("integration-ann-result-{idx}"))
                                .flex()
                                .items_start()
                                .gap(px(8.))
                                .px(px(8.))
                                .py(px(6.))
                                .rounded(px(theme.radius_md))
                                .cursor_pointer()
                                .when(is_selected, |d| d.bg(theme.primary_soft))
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.integration_dialog.toggle_annotation(&ann_clone);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_none()
                                        .mt(px(4.))
                                        .size(px(8.))
                                        .rounded_full()
                                        .bg(dot_color),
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
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(12. * theme.scale))
                                                .font_family(theme.font_title.clone())
                                                .text_color(theme.popover_foreground)
                                                .child(SharedString::from(quote_text)),
                                        )
                                        .child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(11. * theme.scale))
                                                .text_color(theme.muted_foreground)
                                                .child(SharedString::from(meta_line)),
                                        ),
                                )
                                .when(!page_label.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(theme.radius_sm))
                                            .border_1()
                                            .border_color(theme.border_soft)
                                            .bg(theme.muted)
                                            .text_size(px(10.5 * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.secondary_foreground)
                                            .whitespace_nowrap()
                                            .child(zn_ui_theme::tf(
                                                zn_i18n::MsgId::ReaderPageAbbr,
                                                &[("page", zn_i18n::Arg::Text(&page_label))],
                                            )),
                                    )
                                })
                                .when(is_selected, |d| {
                                    d.child(icon("check", 13., theme.primary_deep))
                                }),
                        );
                    }
                }

                let mut list_wrap = div()
                    .relative()
                    .flex()
                    .flex_col()
                    .w_full()
                    .when(self.standalone, |d| d.flex_1().min_h(px(120.)))
                    .overflow_hidden()
                    .child(list);
                if let Some(thumb) = scroll_thumb_overlay(&self.results_scroll, theme) {
                    list_wrap = list_wrap.child(thumb);
                }
                col = col.child(list_wrap);
            }
            PickerMode::Library => {
                // Split Library & Collection browser (`#5925`): libraries sorted descending by cited count.
                let selected_lib_id = self.integration_dialog.selected_browser_library_id;
                let selected_col_key = self
                    .integration_dialog
                    .selected_browser_collection_key
                    .clone();
                let mut left_col = div()
                    .id("integration-library-browser-left")
                    .occlude()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(crate::grow(theme.scale, 185.)))
                    .gap(px(2.))
                    .when(self.standalone, |d| d.h_full().min_h(px(120.)))
                    .when(!self.standalone, |d| d.max_h(px(220.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.lib_left_scroll)
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.border)
                    .bg(with_alpha(
                        theme.muted,
                        if self.standalone { 0.85 } else { 1.0 },
                    ))
                    .p(px(5.));

                left_col = left_col.child(
                    div()
                        .px(px(6.))
                        .pt(px(2.))
                        .pb(px(2.))
                        .text_size(px(10. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntLibrariesUpper)),
                );
                for (idx, lib) in self.integration_dialog.ranked_libraries.iter().enumerate() {
                    let is_sel = lib.library_id == selected_lib_id;
                    let lib_id = lib.library_id;
                    let cited_n = lib.cited_count;
                    left_col = left_col.child(
                        div()
                            .id(("integration-browser-lib", idx))
                            .debug_selector(move || format!("integration-browser-lib-{idx}"))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .px(px(6.))
                            .py(px(4.))
                            .rounded(px(theme.radius_sm))
                            .cursor_pointer()
                            .when(is_sel, |d| {
                                d.bg(theme.primary_tint)
                                    .border_1()
                                    .border_color(theme.primary_line)
                            })
                            .when(!is_sel, |d| d.hover(move |s| s.bg(hover_bg)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let state = this.state.clone();
                                this.integration_dialog.selected_browser_library_id = lib_id;
                                this.integration_dialog.selected_browser_collection_key = None;
                                this.integration_dialog.browser_loaded_library_id = None;
                                this.integration_dialog
                                    .ensure_library_browser_loaded(&state, cx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .flex_1()
                                    .min_w_0()
                                    .child(icon(
                                        "library",
                                        12.,
                                        if is_sel {
                                            theme.primary_deep
                                        } else {
                                            theme.muted_foreground
                                        },
                                    ))
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(11.5 * theme.scale))
                                            .font_weight(if is_sel {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::MEDIUM
                                            })
                                            .text_color(if is_sel {
                                                theme.primary_deep
                                            } else {
                                                theme.foreground
                                            })
                                            .child(SharedString::from(lib.name.clone())),
                                    ),
                            )
                            .when(cited_n > 0, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(theme.primary_soft)
                                        .text_size(px(10. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary_deep)
                                        .child(SharedString::from(format!("{cited_n}"))),
                                )
                            }),
                    );
                }

                left_col = left_col.child(
                    div()
                        .px(px(6.))
                        .pt(px(8.))
                        .pb(px(2.))
                        .text_size(px(10. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SidebarHdrCollections)),
                );
                let all_selected = selected_col_key.is_none();
                left_col = left_col.child(
                    div()
                        .id("integration-browser-col-all")
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(5.))
                        .px(px(6.))
                        .py(px(4.))
                        .rounded(px(theme.radius_sm))
                        .cursor_pointer()
                        .when(all_selected, |d| d.bg(theme.background))
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.integration_dialog.selected_browser_collection_key = None;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(if all_selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if all_selected {
                                    theme.primary_deep
                                } else {
                                    theme.secondary_foreground
                                })
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntAllItems)),
                        )
                        .child(
                            div()
                                .text_size(px(10. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(SharedString::from(
                                    self.integration_dialog.browser_items.len().to_string(),
                                )),
                        ),
                );
                for (idx, c_row) in self
                    .integration_dialog
                    .browser_collections
                    .iter()
                    .enumerate()
                {
                    let is_col_sel = selected_col_key.as_deref() == Some(c_row.key.as_str());
                    let ck = c_row.key.clone();
                    let indent = 6. + (c_row.depth.min(5) as f32) * 10.;
                    left_col = left_col.child(
                        div()
                            .id(("integration-browser-col", idx))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(4.))
                            .pl(px(indent))
                            .pr(px(6.))
                            .py(px(3.5))
                            .rounded(px(theme.radius_sm))
                            .cursor_pointer()
                            .when(is_col_sel, |d| d.bg(theme.background))
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.integration_dialog.selected_browser_collection_key =
                                    Some(ck.clone());
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .flex_1()
                                    .min_w_0()
                                    .child(icon(
                                        "folder",
                                        11.5,
                                        if is_col_sel {
                                            theme.primary_deep
                                        } else {
                                            theme.muted_foreground
                                        },
                                    ))
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(11.5 * theme.scale))
                                            .font_weight(if is_col_sel {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_col_sel {
                                                theme.primary_deep
                                            } else {
                                                theme.foreground
                                            })
                                            .child(SharedString::from(c_row.name.clone())),
                                    ),
                            )
                            .when(c_row.item_count > 0, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_size(px(10. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(SharedString::from(c_row.item_count.to_string())),
                                )
                            }),
                    );
                }

                // Right column: items in the selected library / collection (cached across frames)
                let browser_items_rev = self.integration_dialog.browser_items_rev;
                let browser_items_len = self.integration_dialog.browser_items.len();
                let browser_lib_id = self.integration_dialog.browser_loaded_library_id;
                if self.integration_dialog.cached_browser_items_rev != browser_items_rev
                    || self.integration_dialog.cached_browser_items_len != browser_items_len
                    || self.integration_dialog.cached_browser_library_id != browser_lib_id
                    || self.integration_dialog.cached_browser_col_key != selected_col_key
                    || self.integration_dialog.cached_browser_notes_only != notes_only
                    || self.integration_dialog.cached_browser_query != query
                {
                    let member_set = selected_col_key.as_deref().and_then(|k| {
                        self.integration_dialog
                            .browser_collection_members
                            .get(k)
                    });
                    self.integration_dialog.cached_browser_matches = filter_library_items_scoped(
                        &self.integration_dialog.browser_items,
                        &query,
                        notes_only,
                        member_set,
                    )
                    .into_iter()
                    .cloned()
                    .collect();
                    self.integration_dialog
                        .cached_browser_query
                        .clone_from(&query);
                    self.integration_dialog.cached_browser_items_rev = browser_items_rev;
                    self.integration_dialog.cached_browser_items_len = browser_items_len;
                    self.integration_dialog.cached_browser_library_id = browser_lib_id;
                    self.integration_dialog
                        .cached_browser_col_key
                        .clone_from(&selected_col_key);
                    self.integration_dialog.cached_browser_notes_only = notes_only;
                }

                let mut right_col = div()
                    .id("integration-library-browser-right")
                    .occlude()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .when(self.standalone, |d| d.h_full().min_h(px(120.)))
                    .when(!self.standalone, |d| d.max_h(px(220.)))
                    .overflow_y_scroll()
                    .track_scroll(&self.lib_right_scroll)
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.border)
                    .bg(with_alpha(
                        theme.background,
                        if self.standalone { 0.78 } else { 1.0 },
                    ))
                    .p(px(4.));

                if self.integration_dialog.cached_browser_matches.is_empty() {
                    right_col = right_col.child(
                        div()
                            .px(px(10.))
                            .py(px(18.))
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(if query.trim().is_empty() {
                                zn_ui_theme::tr(zn_i18n::MsgId::IntEmptyNoColItems)
                            } else {
                                zn_ui_theme::tr(zn_i18n::MsgId::IntEmptyNoMatchSel)
                            }),
                    );
                } else {
                    for (idx, item) in self
                        .integration_dialog
                        .cached_browser_matches
                        .iter()
                        .enumerate()
                    {
                        let already_added = self
                            .integration_dialog
                            .cluster
                            .iter()
                            .any(|c| c.key.as_deref() == Some(item.key.as_str()));
                        let mut meta_parts = Vec::new();
                        if !item.creators_summary.trim().is_empty() {
                            meta_parts.push(item.creators_summary.trim().to_owned());
                        }
                        if let Some(y) = item.year {
                            meta_parts.push(y.to_string());
                        }
                        if let Some(ck) = item_citation_key(item) {
                            meta_parts.push(format!("@{ck}"));
                        }
                        let meta_line = meta_parts.join(" · ");
                        let item_clone = item.clone();
                        let row_title = if item.title.trim().is_empty() {
                            "(Untitled)".to_owned()
                        } else {
                            item.title.clone()
                        };
                        right_col = right_col.child(
                            div()
                                .id(("integration-library-result", idx))
                                .debug_selector(move || format!("integration-library-result-{idx}"))
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .px(px(7.))
                                .py(px(5.))
                                .rounded(px(theme.radius_md))
                                .cursor_pointer()
                                .when(already_added, |d| d.bg(theme.primary_soft))
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let state = this.state.clone();
                                    this.integration_dialog
                                        .add_library_item_with_state(&item_clone, &state, cx);
                                    if this.integration_dialog.is_universal() {
                                        this.integration_dialog
                                            .sync_universal_cluster(&state, cx);
                                    }
                                    cx.notify();
                                }))
                                .child(icon(
                                    item_type_icon(&item.item_type),
                                    13.,
                                    if already_added {
                                        theme.primary_deep
                                    } else {
                                        theme.muted_foreground
                                    },
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(1.))
                                        .child(
                                            div()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(12. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.popover_foreground)
                                                .child(SharedString::from(row_title)),
                                        )
                                        .when(!meta_line.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(10.5 * theme.scale))
                                                    .text_color(theme.muted_foreground)
                                                    .child(SharedString::from(meta_line)),
                                            )
                                        }),
                                )
                                .when(already_added, |d| {
                                    d.child(icon("check", 12.5, theme.primary_deep))
                                }),
                        );
                    }
                }

                let split = div()
                    .flex()
                    .flex_row()
                    .gap(px(8.))
                    .w_full()
                    .when(self.standalone, |d| d.flex_1().min_h(px(120.)))
                    .overflow_hidden()
                    .child(left_col)
                    .child(right_col);
                col = col.child(split);
            }
        }

        // Quick fields for the active cluster item
        if mode != PickerMode::Annotations
            && let Some(active_idx) = self.integration_dialog.active_cluster_idx
            && let Some(active_item) = self.integration_dialog.cluster.get(active_idx)
        {
            let suppress_author = active_item.suppress_author;
            let active_name = if active_item.title.trim().is_empty() {
                active_item.chip_label()
            } else {
                truncate_chars(active_item.title.trim(), 48)
            };
            let suggested_loc = self.integration_dialog.suggested_locator_for_active();
            let sug_applied = suggested_loc
                .as_deref()
                .is_some_and(|s| active_item.locator.trim() == s.trim());
            let sug_hover = with_alpha(theme.primary, 0.12);
            let mut options_header = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tf(
                        zn_i18n::MsgId::ChromeIntOptionsFor,
                        &[("name", zn_i18n::Arg::Text(&active_name))],
                    )),
                );
            if let Some(sug) = suggested_loc {
                let label = zn_ui_theme::tf(
                    zn_i18n::MsgId::IntUseOpenPage,
                    &[("page", zn_i18n::Arg::Text(&sug))],
                );
                options_header = options_header.child(
                    div()
                        .id("integration-suggested-locator-pill")
                        .debug_selector(|| "integration-suggested-locator-pill".into())
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .h(px(crate::grow(theme.scale, 21.)))
                        .px(px(7.))
                        .rounded_full()
                        .border_1()
                        .border_color(theme.primary_line)
                        .bg(if sug_applied {
                            theme.primary_tint
                        } else {
                            theme.primary_soft
                        })
                        .cursor_pointer()
                        .hover(move |s| s.bg(sug_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.integration_dialog
                                .apply_suggested_locator_to_active(cx);
                            if this.integration_dialog.is_universal() {
                                let state = this.state.clone();
                                this.integration_dialog.sync_universal_cluster(&state, cx);
                            }
                            cx.notify();
                        }))
                        .child(icon(
                            if sug_applied { "check" } else { "book-open" },
                            10.5,
                            theme.primary_deep,
                        ))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .child(SharedString::from(label)),
                        ),
                );
            }
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .p(px(10.))
                    .child(options_header)
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(8.))
                            .w_full()
                            .child(labeled_mini_input(
                                zn_ui_theme::tr(zn_i18n::MsgId::IntLblLocator).as_ref(),
                                self.integration_dialog.locator_input.clone(),
                                theme,
                            ))
                            .child(labeled_mini_input(
                                zn_ui_theme::tr(zn_i18n::MsgId::IntLblPrefix).as_ref(),
                                self.integration_dialog.prefix_input.clone(),
                                theme,
                            ))
                            .child(labeled_mini_input(
                                zn_ui_theme::tr(zn_i18n::MsgId::IntLblSuffix).as_ref(),
                                self.integration_dialog.suffix_input.clone(),
                                theme,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt(px(2.))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.popover_foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntSuppressAuthor)),
                            )
                            .child(
                                toggle_switch(
                                    "integration-suppress-author",
                                    suppress_author,
                                    theme,
                                )
                                .debug_selector(|| "integration-suppress-author".into())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(idx) = this.integration_dialog.active_cluster_idx {
                                        if let Some(item) =
                                            this.integration_dialog.cluster.get_mut(idx)
                                        {
                                            item.suppress_author = !item.suppress_author;
                                        }
                                    }
                                    this.integration_dialog.invalidate_preview_cache();
                                    if this.integration_dialog.is_universal() {
                                        let state = this.state.clone();
                                        this.integration_dialog
                                            .sync_universal_cluster(&state, cx);
                                    }
                                    cx.notify();
                                })),
                            ),
                    ),
            );
        }

        let count = self.integration_dialog.cluster.len();
        let ann_count = self.integration_dialog.selected_annotations.len();
        let can_submit = count > 0;
        if is_universal
            && can_submit
            && self.integration_dialog.universal_copied_flash.is_none()
            && let Some(preview_line) = self
                .integration_dialog
                .live_copied_text
                .clone()
                .or_else(|| self.universal_live_preview())
        {
            col = col.child(
                div()
                    .debug_selector(|| "universal-live-preview".into())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.muted)
                    .px(px(8.))
                    .py(px(5.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .child(SharedString::from(preview_line)),
                    )
                    .child(
                        div()
                            .id("cite-picker-autocopied-badge")
                            .debug_selector(|| "cite-picker-autocopied-badge".into())
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.primary_line)
                            .bg(theme.primary_soft)
                            .child(icon("check", 10.5, theme.primary_deep))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.primary_deep)
                                    .whitespace_nowrap()
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntCopiedReady)),
                            ),
                    ),
            );
        } else if !is_universal
            && can_submit
            && let Some(preview_line) = self.integration_dialog.live_preview_cached()
        {
            // Quiet Paper live formatted citation preview strip (`#5916`), cached on signature.
            col = col.child(
                div()
                    .debug_selector(|| "integration-citation-preview".into())
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card_surface_bg())
                    .px(px(9.))
                    .py(px(5.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntPreviewUpper)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(theme.font_title.clone())
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.popover_foreground)
                            .child(SharedString::from(preview_line)),
                    ),
            );
        }

        let primary_label = if self.integration_dialog.editing_existing {
            zn_ui_theme::tr(zn_i18n::MsgId::IntBtnUpdateCitation)
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::IntBtnInsertCitation)
        };
        // A picker started on its own is all of Zinc there is, so what the main window shows as a
        // toast (the outcome of Refresh Clipboard, a failed copy) has to appear in it.
        let notice = (is_universal && self.standalone)
            .then(|| self.state.read(cx).visible_toasts().last())
            .flatten();
        let status_text = if let Some(notice) = notice {
            notice.title.clone()
        } else if mode == PickerMode::Annotations && ann_count > 0 && count == 0 {
            zn_ui_theme::tr_plural(
                zn_i18n::MsgId::IntCountAnnotsSel,
                ann_count as u64,
                &[("count", zn_i18n::Arg::Int(ann_count as i64))],
            )
            .to_string()
        } else if count == 0 {
            zn_ui_theme::tr(zn_i18n::MsgId::IntSelectOneItem).to_string()
        } else if is_universal {
            zn_ui_theme::tr_plural(
                zn_i18n::MsgId::IntCountReadyPaste,
                count as u64,
                &[("count", zn_i18n::Arg::Int(count as i64))],
            )
            .to_string()
        } else {
            zn_ui_theme::tr_plural(
                zn_i18n::MsgId::IntCountItemsSel,
                count as u64,
                &[("count", zn_i18n::Arg::Int(count as i64))],
            )
            .to_string()
        };

        let mut action_buttons = div().flex().items_center().gap(px(8.)).child(
            button(
                "integration-citation-cancel",
                zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                None,
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
        );

        if is_universal {
            action_buttons = action_buttons
                .child(
                    button(
                        "cite-picker-copy-btn",
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonCopy),
                        Some("copy"),
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .debug_selector(|| "cite-picker-copy-btn".into())
                    .when(!can_submit, |d| d.opacity(0.55))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.integration_dialog.cluster.is_empty() {
                            let state = this.state.clone();
                            this.integration_dialog.submit(&state, cx);
                        }
                    })),
                )
                .child(
                    button(
                        "cite-picker-insert-btn",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeCiteInsert),
                        Some("check"),
                        if can_submit {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Outline
                        },
                        30.,
                        theme,
                    )
                    .debug_selector(|| "cite-picker-insert-btn".into())
                    .when(!can_submit, |d| d.opacity(0.55))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.integration_dialog.cluster.is_empty() {
                            let state = this.state.clone();
                            this.integration_dialog.insert_universal(&state, cx);
                        }
                    })),
                );
        } else {
            action_buttons = action_buttons.child(
                button(
                    "integration-citation-submit",
                    primary_label,
                    None,
                    if can_submit {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Outline
                    },
                    30.,
                    theme,
                )
                .debug_selector(|| "integration-citation-submit".into())
                .when(!can_submit, |d| d.opacity(0.55))
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.integration_dialog.cluster.is_empty() {
                        let state = this.state.clone();
                        this.integration_dialog.submit(&state, cx);
                    }
                })),
            );
        }

        col.child(
            div()
                .flex_none()
                .mt(px(4.))
                .when(self.standalone, |d| {
                    d.pt(px(8.)).border_t_1().border_color(theme.border_soft)
                })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(SharedString::from(status_text)),
                )
                .child(action_buttons),
        )
        .into_any_element()
    }

    fn render_integration_prefs(
        &mut self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = self
            .integration_dialog
            .search_input
            .read(cx)
            .text()
            .to_owned();
        let all_styles = available_style_options(
            &self.integration_dialog.extra_styles,
            &self.integration_dialog.selected_style,
        );
        let filtered = filter_styles(&all_styles, &query);
        let selected_style_id = self.integration_dialog.selected_style.clone();
        let selected_style_cat = all_styles
            .iter()
            .find(|s| s.id.eq_ignore_ascii_case(&selected_style_id))
            .map(|s| s.category.as_str())
            .unwrap_or("author-date");
        let show_note_toggle = selected_style_cat == "note"
            || !self.integration_dialog.supported_notes.is_empty();

        let hover_bg = with_alpha(theme.primary, 0.08);
        let mut style_list = div()
            .id("integration-prefs-style-list")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(2.))
            .when(self.standalone, |d| d.flex_1().min_h(px(160.)))
            .when(!self.standalone, |d| d.max_h(px(210.)))
            .overflow_y_scroll()
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(theme.border)
            .bg(with_alpha(theme.background, if self.standalone { 0.78 } else { 1.0 }))
            .p(px(4.));

        if filtered.is_empty() {
            style_list = style_list.child(
                div()
                    .px(px(10.))
                    .py(px(16.))
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntNoStylesMatch)),
            );
        } else {
            for (idx, style) in filtered.iter().enumerate() {
                let is_sel = style.id.eq_ignore_ascii_case(&selected_style_id);
                let style_id = style.id.clone();
                let cat_label = style_category_label(&style.category);
                style_list = style_list.child(
                    div()
                        .id(("integration-style-row", idx))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(theme.radius_md))
                        .cursor_pointer()
                        .when(is_sel, |d| d.bg(theme.primary_soft))
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.integration_dialog.selected_style = style_id.clone();
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12.5 * theme.scale))
                                        .font_weight(if is_sel {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if is_sel {
                                            theme.primary_deep
                                        } else {
                                            theme.popover_foreground
                                        })
                                        .child(SharedString::from(style.title.clone())),
                                )
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(SharedString::from(format!(
                                            "{} · {}",
                                            style.id, cat_label
                                        ))),
                                ),
                        )
                        .when(is_sel, |d| {
                            d.child(icon("check", 13., theme.primary_deep))
                        }),
                );
            }
        }

        // Locale pills
        let mut locales = LOCALE_OPTIONS
            .iter()
            .map(|(code, name)| (code.to_string(), name.to_string()))
            .collect::<Vec<_>>();
        let cur_locale = self.integration_dialog.selected_locale.clone();
        if !cur_locale.is_empty()
            && !locales
                .iter()
                .any(|(code, _)| code.eq_ignore_ascii_case(&cur_locale))
        {
            locales.insert(0, (cur_locale.clone(), cur_locale.clone()));
        }

        let mut locale_pills = div().flex().flex_wrap().gap(px(6.)).w_full();
        for (idx, (code, label)) in locales.into_iter().enumerate() {
            let active = code.eq_ignore_ascii_case(&cur_locale);
            let code_click = code.clone();
            locale_pills = locale_pills.child(
                div()
                    .id(("integration-locale", idx))
                    .flex()
                    .h(px(crate::grow(theme.scale, 26.)))
                    .items_center()
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .px(px(9.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.integration_dialog.selected_locale = code_click.clone();
                        cx.notify();
                    }))
                    .child(
                        div()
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
                            .whitespace_nowrap()
                            .child(SharedString::from(format!("{label} ({code})"))),
                    ),
            );
        }

        let note_type = self.integration_dialog.note_type;
        let delay_updates = self.integration_dialog.delay_citation_updates;
        let auto_abbr = self.integration_dialog.automatic_journal_abbreviations;
        let prefs_desc = if self.integration_dialog.is_new_doc {
            zn_ui_theme::tr(zn_i18n::MsgId::IntDocPrefsStart)
        } else {
            zn_ui_theme::tr(zn_i18n::MsgId::IntDocPrefsChange)
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .when(self.standalone, |d| d.flex_1().min_h_0())
            .child(dialog_title(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntDocPrefsTitle).as_ref(), theme))
            .child(dialog_description(prefs_desc, theme))
            .child(self.integration_dialog.search_input.clone())
            .child(style_list)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ColLanguage)),
                    )
                    .child(locale_pills),
            );

        if show_note_toggle {
            let is_footnotes = note_type != 2;
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.popover_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntDisplayAs)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .rounded(px(theme.radius_lg))
                            .bg(theme.muted)
                            .p(px(2.))
                            .child(
                                div()
                                    .id("integration-note-footnotes")
                                    .flex()
                                    .h(px(crate::grow(theme.scale, 26.)))
                                    .items_center()
                                    .rounded(px(theme.radius_md))
                                    .px(px(10.))
                                    .cursor_pointer()
                                    .when(is_footnotes, |d| {
                                        d.bg(theme.background).shadow(theme.sm_shadow())
                                    })
                                    .when(!is_footnotes, |d| d.hover(move |s| s.bg(hover_bg)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.integration_dialog.note_type = 1;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .font_weight(if is_footnotes {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(theme.foreground)
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntFootnotes)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("integration-note-endnotes")
                                    .flex()
                                    .h(px(crate::grow(theme.scale, 26.)))
                                    .items_center()
                                    .rounded(px(theme.radius_md))
                                    .px(px(10.))
                                    .cursor_pointer()
                                    .when(!is_footnotes, |d| {
                                        d.bg(theme.background).shadow(theme.sm_shadow())
                                    })
                                    .when(is_footnotes, |d| d.hover(move |s| s.bg(hover_bg)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.integration_dialog.note_type = 2;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .font_weight(if !is_footnotes {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(theme.foreground)
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntEndnotes)),
                                    ),
                            ),
                    ),
            );
        }

        col = col
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.popover_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntAutoAbbrev)),
                    )
                    .child(
                        toggle_switch("integration-auto-abbr", auto_abbr, theme).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.integration_dialog.automatic_journal_abbreviations =
                                    !this.integration_dialog.automatic_journal_abbreviations;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.popover_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntDelayUpdates)),
                    )
                    .child(
                        toggle_switch("integration-delay-updates", delay_updates, theme).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.integration_dialog.delay_citation_updates =
                                    !this.integration_dialog.delay_citation_updates;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .mt(px(4.))
                    .when(self.standalone, |d| {
                        d.pt(px(8.)).border_t_1().border_color(theme.border_soft)
                    })
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "integration-prefs-cancel",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "integration-prefs-save",
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromeSavePreferences),
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let state = this.state.clone();
                            this.integration_dialog.submit(&state, cx);
                        })),
                    ),
            );

        col.into_any_element()
    }

    fn render_integration_bibliography(
        &mut self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let total = self.integration_dialog.bib_entries.len();
        let omitted_count = self
            .integration_dialog
            .bib_entries
            .iter()
            .filter(|e| e.omitted)
            .count();
        let included_count = total.saturating_sub(omitted_count);
        let hover_bg = with_alpha(theme.primary, 0.08);

        let desc = if total == 0 {
            zn_ui_theme::tr(zn_i18n::MsgId::IntBibConfirmDesc)
        } else if omitted_count > 0 {
            zn_ui_theme::tr_plural(
                zn_i18n::MsgId::IntBibIncludedWithOmitted,
                included_count as u64,
                &[
                    ("count", zn_i18n::Arg::Int(included_count as i64)),
                    ("omitted", zn_i18n::Arg::Int(omitted_count as i64)),
                ],
            )
        } else {
            zn_ui_theme::tr_plural(
                zn_i18n::MsgId::IntBibIncludedDesc,
                included_count as u64,
                &[("count", zn_i18n::Arg::Int(included_count as i64))],
            )
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .when(self.standalone, |d| d.flex_1().min_h_0())
            .child(dialog_title(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntEditBibTitle).as_ref(), theme))
            .child(dialog_description(&desc, theme));

        if total > 0 {
            let mut list = div()
                .id("integration-bib-entries")
                .occlude()
                .flex()
                .flex_col()
                .gap(px(2.))
                .when(self.standalone, |d| d.flex_1().min_h(px(120.)))
                .when(!self.standalone, |d| d.max_h(px(240.)))
                .overflow_y_scroll()
                .rounded(px(theme.radius_lg))
                .border_1()
                .border_color(theme.border)
                .bg(with_alpha(theme.background, if self.standalone { 0.78 } else { 1.0 }))
                .p(px(4.));

            for (idx, entry) in self.integration_dialog.bib_entries.iter().enumerate() {
                let included = !entry.omitted;
                let has_key = entry.key.as_deref().is_some_and(|k| !k.is_empty());
                let display_text = if entry.text.trim().is_empty() {
                    entry.default_text.trim().to_owned()
                } else {
                    entry.text.trim().to_owned()
                };
                let label = if display_text.is_empty() {
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::IntBibReferenceN,
                        &[("num", zn_i18n::Arg::Int((idx + 1) as i64))],
                    )
                    .to_string()
                } else {
                    display_text
                };

                list = list.child(
                    div()
                        .id(("integration-bib-entry", idx))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(theme.radius_md))
                        .when(has_key, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(ent) = this.integration_dialog.bib_entries.get_mut(idx) {
                                if ent.key.as_deref().is_some_and(|k| !k.is_empty()) {
                                    ent.omitted = !ent.omitted;
                                    cx.notify();
                                }
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .size(px(16.))
                                .items_center()
                                .justify_center()
                                .rounded(px(theme.radius_sm))
                                .border_1()
                                .when(included, |d| {
                                    d.border_color(theme.primary)
                                        .bg(theme.primary)
                                        .child(icon("check", 11., theme.primary_foreground))
                                })
                                .when(!included, |d| {
                                    d.border_color(theme.border).bg(theme.background)
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(if included {
                                    theme.popover_foreground
                                } else {
                                    theme.muted_foreground
                                })
                                .child(SharedString::from(label)),
                        ),
                );
            }
            col = col.child(list);
        }

        col.child(
            div()
                .flex_none()
                .mt(px(4.))
                .when(self.standalone, |d| {
                    d.pt(px(8.)).border_t_1().border_color(theme.border_soft)
                })
                .flex()
                .items_center()
                .flex_wrap()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "integration-bib-cancel",
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                )
                .child(
                    button(
                        "integration-bib-submit",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeUpdateBibliography),
                        None,
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let state = this.state.clone();
                        this.integration_dialog.submit(&state, cx);
                    })),
                ),
        )
        .into_any_element()
    }

    fn render_integration_unknown(
        &self,
        kind: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(zn_ui_theme::tr(zn_i18n::MsgId::ChromeIntWpRequestTitle).as_ref(), theme))
            .child(dialog_description(
                zn_ui_theme::tf(
                    zn_i18n::MsgId::IntUnsupportedReq,
                    &[("kind", zn_i18n::Arg::Text(kind))],
                ),
                theme,
            ))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_end()
                    .child(
                        button(
                            "integration-unknown-close",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
            .into_any_element()
    }
}

/// The name of the Alt key on this computer, as `Chord::display` writes it.
pub(super) fn alt_key_name() -> &'static str {
    if zn_ui_state::shortcuts::is_macos_platform() {
        "Option"
    } else {
        "Alt"
    }
}

/// Says which format the picker will copy, why it starts with that one, and how to change it.
fn universal_format_line(format: UniversalCiteFormat, app: Option<&str>, style: &str) -> String {
    let format = zn_ui_state::universal_cite_format_label(format);
    let format = format.as_str();
    let alt = alt_key_name();
    match app {
        Some(app) => zn_ui_theme::tf(
            zn_i18n::MsgId::IntFormatForApp,
            &[
                ("format", zn_i18n::Arg::Text(format.as_ref())),
                ("app", zn_i18n::Arg::Text(app)),
                ("style", zn_i18n::Arg::Text(style)),
                ("alt", zn_i18n::Arg::Ltr(alt)),
            ],
        )
        .to_string(),
        None => zn_ui_theme::tf(
            zn_i18n::MsgId::IntFormatLastTime,
            &[
                ("format", zn_i18n::Arg::Text(format.as_ref())),
                ("style", zn_i18n::Arg::Text(style)),
                ("alt", zn_i18n::Arg::Ltr(alt)),
            ],
        )
        .to_string(),
    }
}

fn labeled_mini_input(
    label: &str,
    input: Entity<ZnTextInput>,
    theme: &ThemeTokens,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(4.))
        .child(
            div()
                .text_size(px(11. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(SharedString::from(label.to_owned())),
        )
        .child(input)
}

pub(crate) fn first_creator_short(creators: &str) -> String {
    let first = creators
        .split([';', ','])
        .next()
        .map(str::trim)
        .unwrap_or("");
    if first.is_empty() {
        return truncate_chars(creators.trim(), 20);
    }
    if creators.contains(',') || creators.contains(';') {
        let rest_nonempty = creators
            .split([';', ','])
            .skip(1)
            .any(|s| !s.trim().is_empty());
        if rest_nonempty {
            return format!("{} et al.", truncate_chars(first, 18));
        }
    }
    truncate_chars(first, 22)
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

pub(crate) fn item_citation_key(item: &ItemSummary) -> Option<String> {
    if let Some(ref fields) = item.fields {
        if let Some(ck) = fields.get("citationKey").and_then(|v| v.as_str()) {
            let trimmed = ck.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        if let Some(extra) = fields.get("extra").and_then(|v| v.as_str()) {
            for line in extra.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed
                    .strip_prefix("Citation Key:")
                    .or_else(|| trimmed.strip_prefix("citation key:"))
                {
                    let val = rest.trim();
                    if !val.is_empty() {
                        return Some(val.to_owned());
                    }
                }
            }
        }
    }
    None
}

/// Record an open-reader page label suggestion for `item.key` (`#6015`) and auto-fill
/// `item.locator` when it is currently empty. Existing non-empty locators are preserved.
pub(crate) fn apply_suggested_locator(
    item: &mut ClusterItem,
    open_page: Option<&str>,
    suggested_locators: &mut HashMap<String, String>,
) {
    let Some(page) = open_page.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    if let Some(ref key) = item.key
        && !key.trim().is_empty()
    {
        suggested_locators.insert(key.clone(), page.to_owned());
    }
    if item.locator.trim().is_empty() {
        item.locator = page.to_owned();
        if item.label.trim().is_empty() {
            item.label = "page".to_owned();
        }
    }
}

/// Merge comma-separated page labels cleanly, deduplicating while preserving first-seen order.
pub(crate) fn merge_page_labels(existing: &str, additions: &[&str]) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut push_unique = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        if !seen.iter().any(|s| s == trimmed) {
            seen.push(trimmed.to_owned());
        }
    };
    for part in existing.split(',') {
        push_unique(part);
    }
    for add in additions {
        for part in add.split(',') {
            push_unique(part);
        }
    }
    seen.join(", ")
}

/// Group selected annotation chips by parent `item_key` and merge their page labels into
/// citation cluster chips (`#6037`). Returns the number of annotation chips processed.
pub(crate) fn convert_annotations_to_cluster(
    existing_cluster: &mut Vec<ClusterItem>,
    annotations: &[AnnotationEntry],
) -> usize {
    if annotations.is_empty() {
        return 0;
    }
    let mut order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, (&AnnotationEntry, Vec<&str>)> = HashMap::new();
    for ann in annotations {
        let key = ann.parent_item_key.trim();
        if key.is_empty() {
            continue;
        }
        let entry = grouped.entry(key.to_owned()).or_insert_with(|| {
            order.push(key.to_owned());
            (ann, Vec::new())
        });
        let page = ann.page_label.trim();
        if !page.is_empty() {
            entry.1.push(page);
        }
    }
    for parent_key in order {
        let Some((first, pages)) = grouped.remove(&parent_key) else {
            continue;
        };
        if let Some(existing) = existing_cluster
            .iter_mut()
            .find(|c| c.key.as_deref() == Some(parent_key.as_str()))
        {
            let merged = merge_page_labels(&existing.locator, &pages);
            if !merged.is_empty() {
                existing.locator = merged;
                existing.label = "page".to_owned();
            }
        } else {
            let merged = merge_page_labels("", &pages);
            existing_cluster.push(ClusterItem {
                key: Some(parent_key),
                existing_idx: None,
                title: first.item_title.clone(),
                creators: first.item_creators.clone(),
                year: first.item_year.map(|y| y.to_string()).unwrap_or_default(),
                citation_key: first.citation_key.clone(),
                locator: merged,
                label: "page".to_owned(),
                prefix: String::new(),
                suffix: String::new(),
                suppress_author: false,
                author_only: false,
            });
        }
    }
    annotations.len()
}

/// Filter PDF annotations live by multi-token case-insensitive matching across quote text,
/// comment, paper title, creators, citation key, and page label.
pub(crate) fn filter_annotations<'a>(
    annotations: &'a [AnnotationEntry],
    query: &str,
) -> Vec<&'a AnnotationEntry> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    let mut out = Vec::new();
    for ann in annotations {
        if !tokens.is_empty() {
            let text_lc = ann.text.to_ascii_lowercase();
            let comment_lc = ann.comment.to_ascii_lowercase();
            let title_lc = ann.item_title.to_ascii_lowercase();
            let creators_lc = ann.item_creators.to_ascii_lowercase();
            let page_lc = ann.page_label.to_ascii_lowercase();
            let ck_lc = ann
                .citation_key
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let year_str = ann.item_year.map(|y| y.to_string()).unwrap_or_default();

            let matched = tokens.iter().all(|tok| {
                text_lc.contains(tok)
                    || comment_lc.contains(tok)
                    || title_lc.contains(tok)
                    || creators_lc.contains(tok)
                    || page_lc.contains(tok)
                    || ck_lc.contains(tok)
                    || year_str.contains(tok)
            });
            if !matched {
                continue;
            }
        }
        out.push(ann);
        if out.len() >= MAX_ANNOTATION_RESULTS {
            break;
        }
    }
    out
}

/// Sort libraries descending by cited count in the current document (`#5925`), with stable
/// deterministic tie-breaking: My Library (`id == 1`) first, then case-insensitive name, then id.
pub(crate) fn sort_libraries_by_cited_count(
    libraries: &[LibraryRankEntry],
) -> Vec<LibraryRankEntry> {
    let mut out = libraries.to_vec();
    out.sort_by(|a, b| {
        Reverse(a.cited_count)
            .cmp(&Reverse(b.cited_count))
            .then_with(|| (a.library_id != 1).cmp(&(b.library_id != 1)))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.library_id.cmp(&b.library_id))
    });
    out
}

fn compute_ranked_libraries(
    st: &AppState,
    item_library_map: &HashMap<String, i64>,
    cited_keys_from_doc: &[String],
    cluster: &[ClusterItem],
) -> Vec<LibraryRankEntry> {
    let mut cited_keys: HashSet<&str> = HashSet::new();
    for k in cited_keys_from_doc {
        let t = k.trim();
        if !t.is_empty() {
            cited_keys.insert(t);
        }
    }
    for c in cluster {
        if let Some(ref k) = c.key {
            let t = k.trim();
            if !t.is_empty() {
                cited_keys.insert(t);
            }
        }
    }
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for k in cited_keys {
        if let Some(&lib_id) = item_library_map.get(k) {
            *counts.entry(lib_id).or_insert(0) += 1;
        }
    }
    let mut entries: Vec<LibraryRankEntry> = st
        .libraries
        .iter()
        .filter(|lib| !lib.removed)
        .map(|lib| LibraryRankEntry {
            library_id: lib.id,
            name: if lib.name.trim().is_empty() {
                if lib.id == 1 {
                    zn_ui_theme::tr(zn_i18n::MsgId::SidebarMyLibrary).to_string()
                } else {
                    zn_ui_theme::tf(
                        zn_i18n::MsgId::IntGroupN,
                        &[("id", zn_i18n::Arg::Int(lib.id))],
                    )
                    .to_string()
                }
            } else {
                lib.name.clone()
            },
            cited_count: counts.get(&lib.id).copied().unwrap_or(0),
        })
        .collect();
    if entries.is_empty() {
        entries.push(LibraryRankEntry {
            library_id: st.library_id,
            name: zn_ui_theme::tr(zn_i18n::MsgId::SidebarMyLibrary).to_string(),
            cited_count: counts.get(&st.library_id).copied().unwrap_or(0),
        });
    }
    sort_libraries_by_cited_count(&entries)
}

/// Stably reorder filtered citation search results so items from libraries with more citations
/// in the current document appear first (`#5925`). No-op when no library has cited items.
pub(crate) fn prioritize_items_by_library_rank<'a>(
    items: &[&'a ItemSummary],
    ranked_libraries: &[LibraryRankEntry],
    item_library_map: &HashMap<String, i64>,
) -> Vec<&'a ItemSummary> {
    let mut out: Vec<&'a ItemSummary> = items.to_vec();
    if !ranked_libraries.iter().any(|l| l.cited_count > 0) {
        return out;
    }
    let rank_pos: HashMap<i64, usize> = ranked_libraries
        .iter()
        .enumerate()
        .map(|(idx, l)| (l.library_id, idx))
        .collect();
    let fallback = ranked_libraries.len();
    out.sort_by_key(|item| {
        item_library_map
            .get(&item.key)
            .and_then(|lib_id| rank_pos.get(lib_id).copied())
            .unwrap_or(fallback)
    });
    out
}

/// Flatten `(key, name, parent_key, item_count)` collection rows into indented tree order.
pub(crate) fn build_collection_tree_rows(
    raw: &[(String, String, Option<String>, i64)],
) -> Vec<BrowserCollectionRow> {
    let known: HashSet<&str> = raw.iter().map(|(k, _, _, _)| k.as_str()).collect();
    let mut children: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
    for (idx, (_, _, parent, _)) in raw.iter().enumerate() {
        let p = parent
            .as_deref()
            .filter(|pk| !pk.is_empty() && known.contains(*pk));
        children.entry(p).or_default().push(idx);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut visited = HashSet::new();
    fn visit(
        parent: Option<&str>,
        depth: usize,
        raw: &[(String, String, Option<String>, i64)],
        children: &HashMap<Option<&str>, Vec<usize>>,
        visited: &mut HashSet<usize>,
        out: &mut Vec<BrowserCollectionRow>,
    ) {
        let Some(idxs) = children.get(&parent) else {
            return;
        };
        for &idx in idxs {
            if !visited.insert(idx) {
                continue;
            }
            let (ref key, ref name, ref parent_key, item_count) = raw[idx];
            out.push(BrowserCollectionRow {
                key: key.clone(),
                name: name.clone(),
                parent_key: parent_key.clone(),
                item_count,
                depth,
            });
            visit(Some(key.as_str()), depth + 1, raw, children, visited, out);
        }
    }
    visit(None, 0, raw, &children, &mut visited, &mut out);
    // Append any unreachable rows (e.g. defensive cycle guard).
    for (idx, (key, name, parent_key, item_count)) in raw.iter().enumerate() {
        if visited.insert(idx) {
            out.push(BrowserCollectionRow {
                key: key.clone(),
                name: name.clone(),
                parent_key: parent_key.clone(),
                item_count: *item_count,
                depth: 0,
            });
        }
    }
    out
}

fn query_library_annotations(st: &AppState) -> Vec<AnnotationEntry> {
    const SQL: &str = "SELECT \
        a.key AS ann_key, \
        a.attachment_key AS att_key, \
        a.data AS ann_data, \
        COALESCE(att.parent_key, att.key) AS parent_item_key, \
        COALESCE(p.title, att.title, '') AS item_title, \
        COALESCE(p.creators_summary, att.creators_summary, '') AS item_creators, \
        COALESCE(p.year, att.year) AS item_year, \
        COALESCE(p.library_id, att.library_id, 1) AS library_id, \
        (SELECT k.key FROM bbt_keys k WHERE k.item_key = COALESCE(att.parent_key, att.key) LIMIT 1) AS citekey \
        FROM annotations a \
        JOIN items att ON att.key = a.attachment_key \
        LEFT JOIN items p ON p.key = att.parent_key \
        WHERE att.deleted = 0 AND (p.key IS NULL OR p.deleted = 0) \
        ORDER BY a.date_modified DESC, a.key ASC \
        LIMIT 400";
    let Ok(rows) = st.db().query_rows(SQL, &[]) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let Some(ann_key) = r.get_str("ann_key").map(str::to_owned) else {
            continue;
        };
        let attachment_key = r.get_str("att_key").unwrap_or("").to_owned();
        let parent_item_key = r.get_str("parent_item_key").unwrap_or("").to_owned();
        if parent_item_key.is_empty() {
            continue;
        }
        let item_title = r.get_str("item_title").unwrap_or("").to_owned();
        let item_creators = r.get_str("item_creators").unwrap_or("").to_owned();
        let item_year = r.get_i64("item_year");
        let library_id = r.get_i64("library_id").unwrap_or(1);
        let citation_key = r
            .get_str("citekey")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let raw_data = r.get_str("ann_data").unwrap_or("{}");
        let val: serde_json::Value =
            serde_json::from_str(raw_data).unwrap_or(serde_json::Value::Null);
        let text = val
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let comment = val
            .get("comment")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let color = val
            .get("color")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let page_label = val
            .get("pageLabel")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                val.get("position")
                    .and_then(|p| p.get("pageIndex"))
                    .and_then(serde_json::Value::as_i64)
                    .filter(|&idx| idx >= 0)
                    .map(|idx| (idx + 1).to_string())
            })
            .unwrap_or_default();
        let ann_type = val
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("highlight")
            .to_owned();
        let sort_index = val
            .get("sortIndex")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        out.push(AnnotationEntry {
            key: ann_key,
            attachment_key,
            parent_item_key,
            item_title,
            item_creators,
            item_year,
            citation_key,
            text,
            comment,
            color,
            page_label,
            ann_type,
            sort_index,
            library_id,
        });
    }
    out
}

fn query_library_browser_data(
    st: &AppState,
    library_id: i64,
    notes_only: bool,
) -> (
    Vec<BrowserCollectionRow>,
    HashMap<String, HashSet<String>>,
    Vec<ItemSummary>,
) {
    let col_sql = format!(
        "SELECT c.key, c.name, c.parent_key, \
         (SELECT count(*) FROM collection_items ci JOIN items i ON i.key = ci.item_key \
          WHERE ci.collection_key = c.key AND i.deleted = 0 AND i.parent_key IS NULL) AS item_count \
         FROM collections c \
         WHERE c.library_id = {library_id} \
         ORDER BY c.name COLLATE NOCASE, c.key"
    );
    let mut raw_cols = Vec::new();
    if let Ok(rows) = st.db().query_rows(&col_sql, &[]) {
        for r in rows {
            let Some(key) = r.get_str("key").map(str::to_owned) else {
                continue;
            };
            let name = r.get_str("name").unwrap_or("").to_owned();
            let parent_key = r.get_str("parent_key").map(str::to_owned);
            let item_count = r.get_i64("item_count").unwrap_or(0);
            raw_cols.push((key, name, parent_key, item_count));
        }
    }
    let collections = build_collection_tree_rows(&raw_cols);

    let mem_sql = format!(
        "SELECT ci.collection_key, ci.item_key \
         FROM collection_items ci \
         JOIN collections c ON c.key = ci.collection_key \
         WHERE c.library_id = {library_id}"
    );
    let mut members: HashMap<String, HashSet<String>> = HashMap::new();
    if let Ok(rows) = st.db().query_rows(&mem_sql, &[]) {
        for r in rows {
            if let (Some(ck), Some(ik)) = (r.get_str("collection_key"), r.get_str("item_key")) {
                members
                    .entry(ck.to_owned())
                    .or_default()
                    .insert(ik.to_owned());
            }
        }
    }

    let type_filter = if notes_only {
        "i.item_type = 'note'"
    } else {
        "i.item_type NOT IN ('attachment', 'note', 'annotation')"
    };
    let items_sql = format!(
        "SELECT i.key, i.item_type, i.title, i.creators_summary, i.year, i.publication, i.date_added, \
         (SELECT k.key FROM bbt_keys k WHERE k.item_key = i.key LIMIT 1) AS citekey \
         FROM items i \
         WHERE i.parent_key IS NULL AND i.deleted = 0 AND {type_filter} AND i.library_id = {library_id} \
         ORDER BY i.title COLLATE NOCASE, i.key \
         LIMIT {MAX_LIBRARY_BROWSER_ITEMS}"
    );
    let mut items = Vec::new();
    if let Ok(rows) = st.db().query_rows(&items_sql, &[]) {
        for r in rows {
            let Some(key) = r.get_str("key").map(str::to_owned) else {
                continue;
            };
            let citekey = r
                .get_str("citekey")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let fields = citekey.map(|ck| {
                let mut m = serde_json::Map::new();
                m.insert(
                    "citationKey".to_owned(),
                    serde_json::Value::String(ck.to_owned()),
                );
                m
            });
            items.push(ItemSummary {
                key,
                item_type: r.get_str("item_type").unwrap_or("journalArticle").to_owned(),
                title: r.get_str("title").unwrap_or("").to_owned(),
                creators_summary: r.get_str("creators_summary").unwrap_or("").to_owned(),
                year: r.get_i64("year"),
                publication: r.get_str("publication").map(str::to_owned),
                date_added: r.get_str("date_added").unwrap_or("").to_owned(),
                primary_attachment: None,
                attachment_count: 0,
                note_count: 0,
                fields,
                creators: None,
                tags: None,
            });
        }
    }
    (collections, members, items)
}

/// Deterministic cache signature covering style and every field affecting live preview text.
pub(crate) fn cluster_preview_signature(items: &[ClusterItem], style: &str) -> String {
    let mut sig = String::with_capacity(64 + items.len() * 64);
    sig.push_str(style);
    for item in items {
        sig.push('\x1f');
        sig.push_str(item.key.as_deref().unwrap_or(""));
        sig.push('\x1e');
        sig.push_str(&item.creators);
        sig.push('\x1e');
        sig.push_str(&item.year);
        sig.push('\x1e');
        sig.push_str(&item.title);
        sig.push('\x1e');
        sig.push_str(item.citation_key.as_deref().unwrap_or(""));
        sig.push('\x1e');
        sig.push_str(&item.locator);
        sig.push('\x1e');
        sig.push_str(&item.label);
        sig.push('\x1e');
        sig.push_str(&item.prefix);
        sig.push('\x1e');
        sig.push_str(&item.suffix);
        sig.push('\x1e');
        sig.push(if item.suppress_author { '1' } else { '0' });
        sig.push(if item.author_only { '1' } else { '0' });
    }
    sig
}

fn style_is_numeric(style: &str) -> bool {
    let id = normalize_style_id(style).to_ascii_lowercase();
    if let Some((_, _, cat)) = BUNDLED_STYLES.iter().find(|(sid, _, _)| *sid == id) {
        return *cat == "numeric";
    }
    id.contains("vancouver")
        || id.contains("ieee")
        || id.contains("numeric")
        || id.contains("nature")
        || id.contains("science")
        || id.contains("lancet")
        || id.contains("bmj")
        || id.contains("jama")
        || id.contains("plos")
}

fn locator_prefix_label(label: &str, locator: &str) -> &'static str {
    let loc = locator.trim();
    let is_multi = loc.contains(',') || loc.contains('-') || loc.contains('–');
    match label.trim().to_ascii_lowercase().as_str() {
        "chapter" => "ch.",
        "section" => "sec.",
        "paragraph" => "para.",
        "figure" => "fig.",
        "table" => "tbl.",
        "volume" => "vol.",
        _ if is_multi => "pp.",
        _ => "p.",
    }
}

fn preview_author_text(creators: &str, title: &str) -> String {
    let c = creators.trim();
    if !c.is_empty() {
        if c.contains(" et al") {
            return c.to_owned();
        }
        if c.contains(" and ") {
            return c.replace(" and ", " & ");
        }
        if c.contains(';') {
            let parts: Vec<&str> = c
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            fn surname(raw: &str) -> &str {
                raw.split(',').next().map(str::trim).unwrap_or(raw)
            }
            return match parts.len() {
                0 => String::new(),
                1 => surname(parts[0]).to_owned(),
                2 => format!("{} & {}", surname(parts[0]), surname(parts[1])),
                _ => format!("{} et al.", surname(parts[0])),
            };
        }
        return c.to_owned();
    }
    let t = title.trim();
    if !t.is_empty() {
        truncate_chars(t, 22)
    } else {
        zn_ui_theme::tr(zn_i18n::MsgId::ListGroupUnknown).to_string()
    }
}

/// Fast, synchronous, wasm32-safe in-text citation preview formatter (`#5916`).
pub(crate) fn format_live_citation_preview(items: &[ClusterItem], style: &str) -> String {
    if items.is_empty() {
        return String::new();
    }
    let numeric = style_is_numeric(style);
    let mut parts = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let mut s = String::new();
        if !item.prefix.is_empty() {
            s.push_str(&item.prefix);
            if !item.prefix.ends_with(char::is_whitespace) {
                s.push(' ');
            }
        }
        if numeric {
            s.push_str(&(idx + 1).to_string());
            let loc = item.locator.trim();
            if !loc.is_empty() {
                s.push_str(&format!(", {} {loc}", locator_prefix_label(&item.label, loc)));
            }
        } else {
            let author = preview_author_text(&item.creators, &item.title);
            let year = item.year.trim();
            let year_disp = if year.is_empty() { "n.d." } else { year };
            if item.author_only {
                s.push_str(&author);
            } else if item.suppress_author {
                s.push_str(year_disp);
            } else {
                s.push_str(&author);
                s.push_str(", ");
                s.push_str(year_disp);
            }
            let loc = item.locator.trim();
            if !loc.is_empty() && !item.author_only {
                s.push_str(&format!(", {} {loc}", locator_prefix_label(&item.label, loc)));
            }
        }
        if !item.suffix.is_empty() {
            if !item.suffix.starts_with(char::is_whitespace)
                && !item.suffix.starts_with([',', ';', '.', ':', '!', '?'])
            {
                s.push(' ');
            }
            s.push_str(&item.suffix);
        }
        parts.push(s);
    }
    let joined = parts.join("; ");
    if numeric {
        format!("[{joined}]")
    } else if items.len() == 1 && items[0].author_only {
        joined
    } else {
        format!("({joined})")
    }
}

pub(crate) fn filter_library_items<'a>(
    items: &'a [ItemSummary],
    query: &str,
    notes_only: bool,
) -> Vec<&'a ItemSummary> {
    filter_library_items_scoped(items, query, notes_only, None)
}

fn filter_library_items_scoped<'a>(
    items: &'a [ItemSummary],
    query: &str,
    notes_only: bool,
    member_set: Option<&HashSet<String>>,
) -> Vec<&'a ItemSummary> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    let mut out = Vec::new();
    for item in items {
        if let Some(m) = member_set
            && !m.contains(&item.key)
        {
            continue;
        }
        let ty = item.item_type.as_str();
        if notes_only {
            if ty != "note" {
                continue;
            }
        } else if matches!(ty, "attachment" | "note" | "annotation") {
            continue;
        }

        if !tokens.is_empty() {
            let title_lc = item.title.to_ascii_lowercase();
            let creators_lc = item.creators_summary.to_ascii_lowercase();
            let year_str = item.year.map(|y| y.to_string()).unwrap_or_default();
            let key_lc = item.key.to_ascii_lowercase();
            let citekey_lc = item_citation_key(item)
                .map(|c| c.to_ascii_lowercase())
                .unwrap_or_default();
            let pub_lc = item
                .publication
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();

            let matched = tokens.iter().all(|tok| {
                title_lc.contains(tok)
                    || creators_lc.contains(tok)
                    || year_str.contains(tok)
                    || key_lc.contains(tok)
                    || citekey_lc.contains(tok)
                    || pub_lc.contains(tok)
            });
            if !matched {
                continue;
            }
        }

        out.push(item);
        if out.len() >= MAX_CITATION_RESULTS {
            break;
        }
    }
    out
}

pub(crate) fn normalize_style_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("https://www.zotero.org/styles/")
        .or_else(|| trimmed.strip_prefix("http://www.zotero.org/styles/"))
        .unwrap_or(trimmed);
    stripped.strip_suffix(".csl").unwrap_or(stripped).to_owned()
}

pub(crate) fn available_style_options(
    extra_styles: &[StyleOption],
    current_style: &str,
) -> Vec<StyleOption> {
    let mut out: Vec<StyleOption> = Vec::new();
    let mut push_unique = |opt: StyleOption| {
        if opt.id.is_empty() {
            return;
        }
        if !out
            .iter()
            .any(|existing| existing.id.eq_ignore_ascii_case(&opt.id))
        {
            out.push(opt);
        }
    };

    for s in extra_styles {
        push_unique(s.clone());
    }
    for &(id, title, cat) in BUNDLED_STYLES {
        push_unique(StyleOption {
            id: id.to_owned(),
            title: title.to_owned(),
            category: cat.to_owned(),
        });
    }

    let cur = normalize_style_id(current_style);
    if !cur.is_empty()
        && !out
            .iter()
            .any(|existing| existing.id.eq_ignore_ascii_case(&cur))
    {
        out.push(StyleOption {
            id: cur.clone(),
            title: cur,
            category: "author-date".to_owned(),
        });
    }
    out.sort_by_cached_key(|s| s.title.to_lowercase());
    out
}

pub(crate) fn filter_styles<'a>(styles: &'a [StyleOption], query: &str) -> Vec<&'a StyleOption> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return styles.iter().collect();
    }
    styles
        .iter()
        .filter(|s| {
            let id_lc = s.id.to_ascii_lowercase();
            let title_lc = s.title.to_ascii_lowercase();
            let cat_lc = s.category.to_ascii_lowercase();
            tokens
                .iter()
                .all(|tok| id_lc.contains(tok) || title_lc.contains(tok) || cat_lc.contains(tok))
        })
        .collect()
}

fn style_category_label(cat: &str) -> SharedString {
    use zn_i18n::MsgId;
    zn_ui_theme::tr(match cat {
        "numeric" => MsgId::IntStyleNumeric,
        "note" => MsgId::ListChildNote,
        _ => MsgId::IntStyleAuthorDate,
    })
}

pub(crate) fn parse_citation_payload(json: &str) -> CitationPayload {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return CitationPayload::default();
    };
    let is_note = root
        .get("isNote")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let unsorted = root
        .get("unsorted")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let style = root
        .get("style")
        .and_then(serde_json::Value::as_str)
        .map(normalize_style_id)
        .unwrap_or_default();

    let flex_str = |entry: &serde_json::Value, key: &str| -> String {
        match entry.get(key) {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    };

    let mut items = Vec::new();
    if let Some(arr) = root.get("items").and_then(serde_json::Value::as_array) {
        for (idx, entry) in arr.iter().enumerate() {
            let key = entry
                .get("key")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let title = flex_str(entry, "title");
            let creators = flex_str(entry, "creators");
            let year = flex_str(entry, "year");
            let locator = flex_str(entry, "locator");
            let label = entry
                .get("label")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("page")
                .to_owned();
            let prefix = flex_str(entry, "prefix");
            let suffix = flex_str(entry, "suffix");
            let suppress_author = entry
                .get("suppressAuthor")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let author_only = entry
                .get("authorOnly")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);

            items.push(ClusterItem {
                key,
                existing_idx: Some(idx),
                title,
                creators,
                year,
                citation_key: None,
                locator,
                label,
                prefix,
                suffix,
                suppress_author,
                author_only,
            });
        }
    }

    let mut cited_keys = Vec::new();
    for field in ["citedKeys", "citedItemKeys"] {
        if let Some(arr) = root.get(field).and_then(serde_json::Value::as_array) {
            for entry in arr {
                if let Some(k) = entry
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !cited_keys.iter().any(|existing: &String| existing == k) {
                        cited_keys.push(k.to_owned());
                    }
                }
            }
        }
    }

    CitationPayload {
        is_note,
        unsorted,
        style,
        items,
        cited_keys,
    }
}

pub(crate) fn parse_doc_prefs_payload(json: &str, fallback_style: &str) -> DocPrefsPayload {
    let fallback = {
        let norm = normalize_style_id(fallback_style);
        if norm.is_empty() {
            "apa".to_owned()
        } else {
            norm
        }
    };
    let Some(root) = parse_mini_json(json) else {
        return DocPrefsPayload {
            style: fallback,
            locale: "en-US".to_owned(),
            note_type: 1,
            field_type: "Field".to_owned(),
            supported_notes: Vec::new(),
            delay_citation_updates: false,
            automatic_journal_abbreviations: false,
            is_new: false,
            extra_styles: Vec::new(),
        };
    };

    let raw_style = root
        .get("style")
        .and_then(MiniJson::as_str)
        .map(normalize_style_id)
        .unwrap_or_default();
    let style = if raw_style.is_empty() {
        fallback
    } else {
        raw_style
    };
    let locale = root
        .get("locale")
        .and_then(MiniJson::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en-US")
        .to_owned();
    let note_type = root
        .get("noteType")
        .and_then(MiniJson::as_f64)
        .map(|n| n as i64)
        .filter(|&n| n == 1 || n == 2)
        .unwrap_or(1);
    let field_type = root
        .get("fieldType")
        .and_then(MiniJson::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Field")
        .to_owned();
    let supported_notes = root
        .get("supportedNotes")
        .and_then(MiniJson::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(MiniJson::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let delay_citation_updates = root
        .get("delayCitationUpdates")
        .and_then(MiniJson::as_bool)
        .unwrap_or(false);
    let automatic_journal_abbreviations = root
        .get("automaticJournalAbbreviations")
        .and_then(MiniJson::as_bool)
        .unwrap_or(false);
    let is_new = root
        .get("isNew")
        .and_then(MiniJson::as_bool)
        .unwrap_or(false);

    let mut extra_styles = Vec::new();
    if let Some(arr) = root.get("styles").and_then(MiniJson::as_array) {
        for entry in arr {
            if let Some(id_str) = entry.as_str() {
                let id = normalize_style_id(id_str);
                if !id.is_empty() {
                    extra_styles.push(StyleOption {
                        title: id.clone(),
                        id,
                        category: "author-date".to_owned(),
                    });
                }
            } else if entry.is_object() {
                let id = entry
                    .get("id")
                    .and_then(MiniJson::as_str)
                    .map(normalize_style_id)
                    .unwrap_or_default();
                if !id.is_empty() {
                    let title = entry
                        .get("title")
                        .and_then(MiniJson::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&id)
                        .to_owned();
                    let category = entry
                        .get("category")
                        .and_then(MiniJson::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("author-date")
                        .to_owned();
                    extra_styles.push(StyleOption {
                        id,
                        title,
                        category,
                    });
                }
            }
        }
    }

    DocPrefsPayload {
        style,
        locale,
        note_type,
        field_type,
        supported_notes,
        delay_citation_updates,
        automatic_journal_abbreviations,
        is_new,
        extra_styles,
    }
}

pub(crate) fn parse_bibliography_payload(json: &str) -> Vec<BibEntry> {
    let Some(root) = parse_mini_json(json) else {
        return Vec::new();
    };
    let Some(arr) = root.get("entries").and_then(MiniJson::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .map(|entry| BibEntry {
            key: entry
                .get("key")
                .and_then(MiniJson::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            text: entry
                .get("text")
                .and_then(MiniJson::as_str)
                .unwrap_or("")
                .to_owned(),
            default_text: entry
                .get("defaultText")
                .and_then(MiniJson::as_str)
                .unwrap_or("")
                .to_owned(),
            cited: entry
                .get("cited")
                .and_then(MiniJson::as_bool)
                .unwrap_or(false),
            uncited: entry
                .get("uncited")
                .and_then(MiniJson::as_bool)
                .unwrap_or(false),
            omitted: entry
                .get("omitted")
                .and_then(MiniJson::as_bool)
                .unwrap_or(false),
            custom: entry
                .get("custom")
                .and_then(MiniJson::as_bool)
                .unwrap_or(false),
        })
        .collect()
}

/// Serialize a `CitationChoice` JSON payload matching `zn_zport::integration::CitationChoice`.
pub(crate) fn build_citation_choice_json(items: &[ClusterItem], unsorted: bool) -> String {
    let mut out = String::from("{\"items\":[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('{');
        let mut first = true;
        if let Some(ref key) = item.key
            && !key.is_empty()
        {
            push_json_kv_str(&mut out, &mut first, "key", key);
        }
        if let Some(existing_idx) = item.existing_idx {
            push_json_kv_raw(&mut out, &mut first, "existing", &existing_idx.to_string());
        }
        let loc = item.locator.trim();
        if !loc.is_empty() {
            push_json_kv_str(&mut out, &mut first, "locator", loc);
            let label = if item.label.trim().is_empty() {
                "page"
            } else {
                item.label.trim()
            };
            push_json_kv_str(&mut out, &mut first, "label", label);
        }
        if !item.prefix.is_empty() {
            push_json_kv_str(&mut out, &mut first, "prefix", &item.prefix);
        }
        if !item.suffix.is_empty() {
            push_json_kv_str(&mut out, &mut first, "suffix", &item.suffix);
        }
        if item.suppress_author {
            push_json_kv_raw(&mut out, &mut first, "suppressAuthor", "true");
        }
        if item.author_only {
            push_json_kv_raw(&mut out, &mut first, "authorOnly", "true");
        }
        out.push('}');
    }
    out.push_str("],\"unsorted\":");
    out.push_str(if unsorted { "true" } else { "false" });
    out.push('}');
    out
}

/// Serialize a `DocPrefsChoice` JSON payload matching `zn_zport::integration::DocPrefsChoice`.
pub(crate) fn build_doc_prefs_choice_json(
    style: &str,
    locale: &str,
    note_type: i64,
    field_type: &str,
    delay_citation_updates: bool,
    automatic_journal_abbreviations: bool,
) -> String {
    let mut out = String::from("{");
    let mut first = true;
    push_json_kv_str(&mut out, &mut first, "style", style.trim());
    let loc = if locale.trim().is_empty() {
        "en-US"
    } else {
        locale.trim()
    };
    push_json_kv_str(&mut out, &mut first, "locale", loc);
    let nt = if note_type == 2 { 2 } else { 1 };
    push_json_kv_raw(&mut out, &mut first, "noteType", &nt.to_string());
    let ft = if field_type.trim().is_empty() {
        "Field"
    } else {
        field_type.trim()
    };
    push_json_kv_str(&mut out, &mut first, "fieldType", ft);
    push_json_kv_raw(
        &mut out,
        &mut first,
        "delayCitationUpdates",
        if delay_citation_updates { "true" } else { "false" },
    );
    push_json_kv_raw(
        &mut out,
        &mut first,
        "automaticJournalAbbreviations",
        if automatic_journal_abbreviations {
            "true"
        } else {
            "false"
        },
    );
    out.push('}');
    out
}

/// Serialize a `BibliographyChoice` JSON payload matching `zn_zport::integration::BibliographyChoice`.
pub(crate) fn build_bibliography_choice_json(entries: &[BibEntry]) -> String {
    let mut omitted: Vec<&str> = Vec::new();
    let mut uncited: Vec<&str> = Vec::new();
    let mut custom: BTreeMap<&str, &str> = BTreeMap::new();

    for entry in entries {
        let Some(ref key) = entry.key else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        if entry.omitted {
            omitted.push(key.as_str());
        }
        if entry.uncited && !entry.cited {
            uncited.push(key.as_str());
        }
        if entry.custom && !entry.text.is_empty() {
            custom.insert(key.as_str(), entry.text.as_str());
        }
    }

    let mut out = String::from("{\"omitted\":[");
    for (idx, k) in omitted.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_str(&mut out, k);
    }
    out.push_str("],\"uncited\":[");
    for (idx, k) in uncited.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_str(&mut out, k);
    }
    out.push_str("],\"custom\":{");
    for (idx, (k, text)) in custom.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_str(&mut out, k);
        out.push(':');
        push_json_str(&mut out, text);
    }
    out.push_str("}}");
    out
}

fn push_json_kv_str(out: &mut String, first: &mut bool, key: &str, val: &str) {
    if !*first {
        out.push(',');
    }
    *first = false;
    push_json_str(out, key);
    out.push(':');
    push_json_str(out, val);
}

fn push_json_kv_raw(out: &mut String, first: &mut bool, key: &str, raw_val: &str) {
    if !*first {
        out.push(',');
    }
    *first = false;
    push_json_str(out, key);
    out.push(':');
    out.push_str(raw_val);
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn sample_item(
        key: &str,
        item_type: &str,
        title: &str,
        creators: &str,
        year: Option<i64>,
        citekey: Option<&str>,
    ) -> ItemSummary {
        let mut fields = serde_json::Map::new();
        if let Some(ck) = citekey {
            fields.insert("citationKey".into(), Value::String(ck.into()));
        }
        ItemSummary {
            key: key.into(),
            item_type: item_type.into(),
            title: title.into(),
            creators_summary: creators.into(),
            year,
            publication: Some("Nature".into()),
            date_added: "2025-01-01".into(),
            primary_attachment: None,
            attachment_count: 0,
            note_count: 0,
            fields: Some(fields),
            creators: None,
            tags: None,
        }
    }

    #[test]
    fn the_standalone_window_is_never_taller_than_the_screen() {
        assert_eq!(fit_window_height(660.0, Some(1040.0)), 660.0);
        assert_eq!(fit_window_height(846.0, Some(728.0)), 688.0);
        assert_eq!(fit_window_height(846.0, None), 846.0);
    }

    #[test]
    fn citation_payload_parses_existing_items_and_serializes_choice() {
        let payload = json!({
            "isNote": false,
            "unsorted": true,
            "style": "https://www.zotero.org/styles/vancouver",
            "items": [
                {
                    "key": "ITEM0001",
                    "title": "Deep Learning for \"Clinical\" Data",
                    "creators": "Smith, Jones",
                    "year": "2024",
                    "locator": "42-45",
                    "label": "page",
                    "prefix": "see ",
                    "suffix": " for details",
                    "suppressAuthor": true,
                    "authorOnly": false
                },
                {
                    "key": null,
                    "title": "Embedded Citation",
                    "creators": "Doe",
                    "year": "2020",
                    "locator": "",
                    "label": "page",
                    "prefix": "",
                    "suffix": "",
                    "suppressAuthor": false,
                    "authorOnly": false
                }
            ]
        })
        .to_string();

        let parsed = parse_citation_payload(&payload);
        assert!(!parsed.is_note);
        assert!(parsed.unsorted);
        assert_eq!(parsed.style, "vancouver");
        assert_eq!(parsed.items.len(), 2);
        assert_eq!(parsed.items[0].key.as_deref(), Some("ITEM0001"));
        assert_eq!(parsed.items[0].existing_idx, Some(0));
        assert_eq!(parsed.items[0].locator, "42-45");
        assert!(parsed.items[0].suppress_author);
        assert_eq!(parsed.items[1].key, None);
        assert_eq!(parsed.items[1].existing_idx, Some(1));

        let choice_json = build_citation_choice_json(&parsed.items, parsed.unsorted);
        let v: Value = serde_json::from_str(&choice_json).expect("valid CitationChoice JSON");
        assert_eq!(v["unsorted"], json!(true));
        assert_eq!(v["items"][0]["key"], json!("ITEM0001"));
        assert_eq!(v["items"][0]["existing"], json!(0));
        assert_eq!(v["items"][0]["locator"], json!("42-45"));
        assert_eq!(v["items"][0]["label"], json!("page"));
        assert_eq!(v["items"][0]["prefix"], json!("see "));
        assert_eq!(v["items"][0]["suffix"], json!(" for details"));
        assert_eq!(v["items"][0]["suppressAuthor"], json!(true));
        assert!(v["items"][0].get("authorOnly").is_none());
        assert!(v["items"][1].get("key").is_none());
        assert_eq!(v["items"][1]["existing"], json!(1));
        assert!(v["items"][1].get("locator").is_none());
    }

    #[test]
    fn doc_prefs_payload_and_response_match_schema() {
        let payload = json!({
            "style": "http://www.zotero.org/styles/chicago-note-bibliography",
            "locale": "en-GB",
            "noteType": 2,
            "fieldType": "ReferenceMark",
            "supportedNotes": ["footnotes", "endnotes"],
            "delayCitationUpdates": true,
            "automaticJournalAbbreviations": true,
            "isNew": false,
            "styles": [
                {"id": "custom-med", "title": "Custom Medical Style", "category": "numeric"}
            ]
        })
        .to_string();

        let parsed = parse_doc_prefs_payload(&payload, "apa");
        assert_eq!(parsed.style, "chicago-note-bibliography");
        assert_eq!(parsed.locale, "en-GB");
        assert_eq!(parsed.note_type, 2);
        assert_eq!(parsed.field_type, "ReferenceMark");
        assert_eq!(parsed.supported_notes, vec!["footnotes", "endnotes"]);
        assert!(parsed.delay_citation_updates);
        assert!(parsed.automatic_journal_abbreviations);
        assert_eq!(parsed.extra_styles.len(), 1);
        assert_eq!(parsed.extra_styles[0].id, "custom-med");

        let catalog = available_style_options(&parsed.extra_styles, &parsed.style);
        assert!(catalog.iter().any(|s| s.id == "custom-med"));
        assert!(catalog.is_sorted_by_key(|s| s.title.to_lowercase()));
        assert!(catalog.iter().any(|s| s.id == "apa"));
        assert!(catalog.iter().any(|s| s.id == "vancouver"));

        let choice_json = build_doc_prefs_choice_json(
            &parsed.style,
            &parsed.locale,
            parsed.note_type,
            &parsed.field_type,
            parsed.delay_citation_updates,
            parsed.automatic_journal_abbreviations,
        );
        let v: Value = serde_json::from_str(&choice_json).expect("valid DocPrefsChoice JSON");
        assert_eq!(v["style"], json!("chicago-note-bibliography"));
        assert_eq!(v["locale"], json!("en-GB"));
        assert_eq!(v["noteType"], json!(2));
        assert_eq!(v["fieldType"], json!("ReferenceMark"));
        assert_eq!(v["delayCitationUpdates"], json!(true));
        assert_eq!(v["automaticJournalAbbreviations"], json!(true));
    }

    #[test]
    fn universal_cite_picker_window_spec_and_sizes() {
        let (title, w_empty, h_empty) =
            integration_dialog_window_spec(UNIVERSAL_CITE_DIALOG_KIND, false, false);
        assert_eq!(title, "Zinc — Citation Manager");
        assert_eq!((w_empty, h_empty), (600.0, 440.0));
        assert_eq!(
            integration_dialog_desired_size(UNIVERSAL_CITE_DIALOG_KIND, true, false),
            (600.0, 660.0)
        );
    }

    #[test]
    fn bibliography_payload_and_response_match_schema() {
        let payload = json!({
            "entries": [
                {
                    "id": "1",
                    "key": "KEY00001",
                    "text": "Smith (2024)",
                    "defaultText": "Smith (2024)",
                    "cited": true,
                    "uncited": false,
                    "omitted": true,
                    "custom": false
                },
                {
                    "id": "2",
                    "key": "KEY00002",
                    "text": "Custom \"Formatted\" Entry\nLine 2",
                    "defaultText": "Jones (2023)",
                    "cited": false,
                    "uncited": true,
                    "omitted": false,
                    "custom": true
                }
            ]
        })
        .to_string();

        let entries = parse_bibliography_payload(&payload);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].omitted);
        assert!(entries[1].uncited);
        assert!(entries[1].custom);

        let choice_json = build_bibliography_choice_json(&entries);
        let v: Value = serde_json::from_str(&choice_json).expect("valid BibliographyChoice JSON");
        assert_eq!(v["omitted"], json!(["KEY00001"]));
        assert_eq!(v["uncited"], json!(["KEY00002"]));
        assert_eq!(
            v["custom"]["KEY00002"],
            json!("Custom \"Formatted\" Entry\nLine 2")
        );
    }

    #[test]
    fn library_search_matches_title_author_year_and_citekey_and_caps_at_40() {
        let mut items = vec![
            sample_item("K1", "journalArticle", "Attention Is All You Need", "Vaswani et al.", Some(2017), Some("vaswani2017")),
            sample_item("K2", "book", "The Art of Computer Programming", "Knuth", Some(1968), Some("knuth1968")),
            sample_item("A1", "attachment", "vaswani2017.pdf", "", None, None),
            sample_item("N1", "note", "Note on Vaswani", "", None, None),
        ];
        for i in 0..50 {
            items.push(sample_item(
                &format!("B{i:02}"),
                "journalArticle",
                &format!("Paper {i}"),
                "Author",
                Some(2025),
                None,
            ));
        }

        let by_citekey = filter_library_items(&items, "vaswani2017", false);
        assert_eq!(by_citekey.len(), 1);
        assert_eq!(by_citekey[0].key, "K1");

        let by_year_and_author = filter_library_items(&items, "knuth 1968", false);
        assert_eq!(by_year_and_author.len(), 1);
        assert_eq!(by_year_and_author[0].key, "K2");

        let notes = filter_library_items(&items, "vaswani", true);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].key, "N1");

        let all = filter_library_items(&items, "", false);
        assert_eq!(all.len(), MAX_CITATION_RESULTS);
    }

    #[test]
    fn floating_dialog_window_specs_match_kind_and_prefix() {
        let (add_t, add_w, add_h) = integration_dialog_window_spec("citation", false, false);
        assert_eq!(add_t, "Zinc — Add Citation");
        assert_eq!((add_w, add_h), (600.0, 390.0));

        let (edit_t, edit_w, edit_h) = integration_dialog_window_spec("citation", true, false);
        assert_eq!(edit_t, "Zinc — Edit Citation");
        assert_eq!((edit_w, edit_h), (600.0, 580.0));

        let (note_t, _, _) = integration_dialog_window_spec("citation", false, true);
        assert_eq!(note_t, "Zinc — Insert Note");

        let (prefs_t, prefs_w, prefs_h) = integration_dialog_window_spec("prefs", false, false);
        assert_eq!(prefs_t, "Zinc — Document Preferences");
        assert_eq!((prefs_w, prefs_h), (580.0, 610.0));

        let (bib_t, bib_w, bib_h) = integration_dialog_window_spec("bibliography", false, false);
        assert_eq!(bib_t, "Zinc — Edit Bibliography");
        assert_eq!((bib_w, bib_h), (560.0, 420.0));

        assert_eq!(
            integration_dialog_desired_size("citation", false, false),
            (600.0, 390.0)
        );
        assert_eq!(
            integration_dialog_desired_size("citation", true, false),
            (600.0, 580.0)
        );
        assert_eq!(
            integration_dialog_desired_size("bibliography", false, false),
            (560.0, 220.0)
        );

        for title in [add_t, edit_t, note_t, prefs_t, bib_t] {
            assert!(
                title.starts_with("Zinc — "),
                "floating window title {title:?} must start with 'Zinc — ' for Win32 targeted lift"
            );
        }
    }

    fn sample_annotation(
        key: &str,
        parent_item_key: &str,
        title: &str,
        creators: &str,
        year: Option<i64>,
        page_label: &str,
        text: &str,
    ) -> AnnotationEntry {
        AnnotationEntry {
            key: key.into(),
            attachment_key: format!("ATT_{parent_item_key}"),
            parent_item_key: parent_item_key.into(),
            item_title: title.into(),
            item_creators: creators.into(),
            item_year: year,
            citation_key: None,
            text: text.into(),
            comment: String::new(),
            color: "#ffd400".into(),
            page_label: page_label.into(),
            ann_type: "highlight".into(),
            sort_index: String::new(),
            library_id: 1,
        }
    }

    #[test]
    fn annotation_conversion_groups_same_item_and_deduplicates_page_locators() {
        let anns = vec![
            sample_annotation("A1", "ITEM_A", "Paper A", "Smith et al.", Some(2026), "12", "Quote 1"),
            sample_annotation("A2", "ITEM_B", "Paper B", "Patel and Chen", Some(2025), "iv", "Quote 2"),
            sample_annotation("A3", "ITEM_A", "Paper A", "Smith et al.", Some(2026), "12", "Quote 3"),
            sample_annotation("A4", "ITEM_A", "Paper A", "Smith et al.", Some(2026), "15, 22", "Quote 4"),
            sample_annotation("A5", "ITEM_A", "Paper A", "Smith et al.", Some(2026), "15", "Quote 5"),
        ];

        let mut cluster = Vec::new();
        let processed = convert_annotations_to_cluster(&mut cluster, &anns);
        assert_eq!(processed, 5);
        assert_eq!(cluster.len(), 2);

        // First-seen parent order preserved; page locators deduplicated in order.
        assert_eq!(cluster[0].key.as_deref(), Some("ITEM_A"));
        assert_eq!(cluster[0].locator, "12, 15, 22");
        assert_eq!(cluster[0].label, "page");
        assert_eq!(cluster[1].key.as_deref(), Some("ITEM_B"));
        assert_eq!(cluster[1].locator, "iv");
        assert_eq!(cluster[1].label, "page");

        // Converting again into an existing cluster merges without duplicating existing locators.
        let extra = vec![
            sample_annotation("A6", "ITEM_A", "Paper A", "Smith et al.", Some(2026), "12, 30", "Quote 6"),
        ];
        convert_annotations_to_cluster(&mut cluster, &extra);
        assert_eq!(cluster.len(), 2);
        assert_eq!(cluster[0].locator, "12, 15, 22, 30");

        // Annotation filtering matches quote text, paper title, author, and page label.
        assert_eq!(filter_annotations(&anns, "quote 4").len(), 1);
        assert_eq!(filter_annotations(&anns, "smith 15").len(), 2);
        assert_eq!(filter_annotations(&anns, "iv").len(), 1);
    }

    #[test]
    fn libraries_sort_by_cited_count_desc_with_stable_tie_breaking() {
        let libs = vec![
            LibraryRankEntry { library_id: 5, name: "zeta".into(), cited_count: 2 },
            LibraryRankEntry { library_id: 1, name: "My Library".into(), cited_count: 0 },
            LibraryRankEntry { library_id: 3, name: "Alpha Group".into(), cited_count: 2 },
            LibraryRankEntry { library_id: 2, name: "Beta Group".into(), cited_count: 5 },
            LibraryRankEntry { library_id: 4, name: "alpha group".into(), cited_count: 2 },
            LibraryRankEntry { library_id: 6, name: "Archive".into(), cited_count: 0 },
        ];
        let sorted = sort_libraries_by_cited_count(&libs);
        let ids: Vec<i64> = sorted.iter().map(|l| l.library_id).collect();
        // 5 cited first -> 2; then 3-way tie at 2 (alpha id=3, alpha id=4, zeta id=5);
        // then 2-way tie at 0 (My Library id=1 before Archive id=6).
        assert_eq!(ids, vec![2, 3, 4, 5, 1, 6]);

        // Items prioritize according to ranked libraries while keeping relative order within a library.
        let i_a = sample_item("KA", "journalArticle", "A", "Author", Some(2024), None);
        let i_b = sample_item("KB", "journalArticle", "B", "Author", Some(2024), None);
        let i_c = sample_item("KC", "journalArticle", "C", "Author", Some(2024), None);
        let mut item_lib_map = HashMap::new();
        item_lib_map.insert("KA".into(), 6);
        item_lib_map.insert("KB".into(), 2);
        item_lib_map.insert("KC".into(), 3);
        let prioritized = prioritize_items_by_library_rank(&[&i_a, &i_b, &i_c], &sorted, &item_lib_map);
        let keys: Vec<&str> = prioritized.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, vec!["KB", "KC", "KA"]);
    }

    #[test]
    fn open_document_page_locator_suggestion_populates_cleanly() {
        let mut suggestions = HashMap::new();
        let mut item = ClusterItem {
            key: Some("OPEN0001".into()),
            existing_idx: None,
            title: "Open Reader Paper".into(),
            creators: "Smith et al.".into(),
            year: "2026".into(),
            citation_key: Some("smith2026".into()),
            locator: String::new(),
            label: "page".into(),
            prefix: String::new(),
            suffix: String::new(),
            suppress_author: false,
            author_only: false,
        };

        // Blank/whitespace open page label is ignored.
        apply_suggested_locator(&mut item, Some("   "), &mut suggestions);
        assert!(item.locator.is_empty());
        assert!(suggestions.is_empty());

        // Non-empty open page auto-fills empty locator and stores suggestion pill value.
        apply_suggested_locator(&mut item, Some(" 14 "), &mut suggestions);
        assert_eq!(item.locator, "14");
        assert_eq!(item.label, "page");
        assert_eq!(suggestions.get("OPEN0001").map(String::as_str), Some("14"));

        // Existing non-empty locator is preserved while suggestion updates cleanly.
        item.locator = "22-25".into();
        apply_suggested_locator(&mut item, Some("iv"), &mut suggestions);
        assert_eq!(item.locator, "22-25");
        assert_eq!(suggestions.get("OPEN0001").map(String::as_str), Some("iv"));
    }

    #[test]
    fn live_citation_preview_formats_and_updates_signature() {
        let mut items = vec![
            ClusterItem {
                key: Some("K1".into()),
                existing_idx: None,
                title: "Paper 1".into(),
                creators: "Smith et al.".into(),
                year: "2026".into(),
                citation_key: None,
                locator: "14".into(),
                label: "page".into(),
                prefix: String::new(),
                suffix: String::new(),
                suppress_author: false,
                author_only: false,
            },
            ClusterItem {
                key: Some("K2".into()),
                existing_idx: None,
                title: "Paper 2".into(),
                creators: "Patel and Chen".into(),
                year: "2025".into(),
                citation_key: None,
                locator: String::new(),
                label: "page".into(),
                prefix: String::new(),
                suffix: String::new(),
                suppress_author: false,
                author_only: false,
            },
        ];

        assert_eq!(
            format_live_citation_preview(&items, "apa"),
            "(Smith et al., 2026, p. 14; Patel & Chen, 2025)"
        );
        assert_eq!(
            format_live_citation_preview(&items, "vancouver"),
            "[1, p. 14; 2]"
        );

        let sig_before = cluster_preview_signature(&items, "apa");
        items[0].locator = "12-15".into();
        items[0].prefix = "see ".into();
        items[0].suppress_author = true;
        let sig_after = cluster_preview_signature(&items, "apa");
        assert_ne!(sig_before, sig_after);
        assert_eq!(
            format_live_citation_preview(&items, "apa"),
            "(see 2026, pp. 12-15; Patel & Chen, 2025)"
        );
        items[0].prefix = "see".into();
        items[0].suppress_author = false;
        assert_eq!(
            format_live_citation_preview(&items, "apa"),
            "(see Smith et al., 2026, pp. 12-15; Patel & Chen, 2025)"
        );
    }

    #[test]
    fn build_collection_tree_rows_indents_nested_collections_and_guards_cycles() {
        let raw = vec![
            ("C1".into(), "Root".into(), None, 5),
            ("C2".into(), "Child".into(), Some("C1".into()), 2),
            ("C3".into(), "Grandchild".into(), Some("C2".into()), 1),
            ("CYC1".into(), "Cycle A".into(), Some("CYC2".into()), 0),
            ("CYC2".into(), "Cycle B".into(), Some("CYC1".into()), 0),
        ];
        let rows = build_collection_tree_rows(&raw);
        assert_eq!(rows.len(), 5);
        assert_eq!((rows[0].key.as_str(), rows[0].depth), ("C1", 0));
        assert_eq!((rows[1].key.as_str(), rows[1].depth), ("C2", 1));
        assert_eq!((rows[2].key.as_str(), rows[2].depth), ("C3", 2));
    }
}
