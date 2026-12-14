//! Native GPUI modal dialogs for word processor integration (LibreOffice, WordCraft, Microsoft Word):
//! - `"citation"`: Add / Edit Citation picker with instant library search, cluster chips, and locator/prefix/suffix options.
//! - `"prefs"`: Document Preferences (citation style filter, locale, footnote/endnote display, update options).
//! - `"bibliography"`: Edit Bibliography summary and entry omit/include review.

use std::collections::BTreeMap;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use zn_ui_state::{
    ActiveDialog, AppState, ItemSummary, UNIVERSAL_CITE_DIALOG_KIND, UniversalCiteFormat,
    UniversalCiteItem, format_latex_cluster, format_pandoc_cluster, format_scannable_cluster,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, WindowDragState, ZnTextInput, button,
    client_decorations, icon, item_type_icon, scroll_thumb_overlay, toggle_switch,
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
                (580.0, 560.0)
            } else {
                (580.0, 390.0)
            }
        }
        "citation" => {
            if has_cluster_items {
                (560.0, 510.0)
            } else {
                (560.0, 340.0)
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

const MAX_CITATION_RESULTS: usize = 40;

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
            "Citation".to_owned()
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
    settings_scroll: ScrollHandle,
    focus_handle: FocusHandle,
    needs_input_focus: bool,
    needs_settings_focus: bool,
    settings_open: bool,
    standalone: bool,
    last_window_title: Option<&'static str>,
    last_window_size: Option<(f32, f32)>,
    /// Where the desktop draws no title bar (GNOME on Wayland), the strip along the top of the
    /// standalone window moves it.
    window_drag: WindowDragState,
}

impl IntegrationDialogView {
    pub fn new(state: Entity<AppState>, standalone: bool, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let mut integration_dialog = IntegrationDialogState::new(cx);
        let style_picker =
            StandaloneStylePickerState::new(|this: &mut Self, cx| this.handle_escape(cx), cx);

        cx.observe(&state, |this, state_entity, cx| {
            zn_ui_theme::hot_call(|| {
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
            settings_scroll: ScrollHandle::new(),
            focus_handle,
            needs_input_focus,
            needs_settings_focus: false,
            settings_open: false,
            standalone,
            last_window_title: None,
            last_window_size: None,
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
            UniversalCiteFormat::PlainText => {
                format!("Plain text in-text citation ({style_label} style)")
            }
            UniversalCiteFormat::Formatted => {
                format!("Rich HTML + plain text in-text citation ({style_label} style)")
            }
            UniversalCiteFormat::Bibliography => {
                format!("Rich HTML + plain text bibliography entry ({style_label} style)")
            }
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
                    let (title, _, _) = integration_dialog_window_spec(
                        &p.kind,
                        self.integration_dialog.editing_existing,
                        self.integration_dialog.is_note,
                    );
                    if self.last_window_title != Some(title) {
                        window.set_window_title(title);
                        self.last_window_title = Some(title);
                    }
                    let desired = integration_dialog_desired_size(&p.kind, has_cluster, has_bib);
                    if self.last_window_size != Some(desired) {
                        let cur = window.viewport_size();
                        let cur_w = f32::from(cur.width);
                        let cur_h = f32::from(cur.height);
                        if (cur_w - desired.0).abs() > 2.0 || (cur_h - desired.1).abs() > 2.0 {
                            window.resize(gpui::size(px(desired.0), px(desired.1)));
                        }
                        self.last_window_size = Some(desired);
                    }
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
                            .child("Waiting for word processor…"),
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
                                    this.integration_dialog.add_library_item(&item, cx);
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
    pub is_note: bool,
    pub unsorted: bool,
    pub citation_style_label: String,
    pub editing_existing: bool,
    pub cluster: Vec<ClusterItem>,
    pub active_cluster_idx: Option<usize>,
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
            ZnTextInput::new("e.g. 42 or 12-15", cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let prefix_input = cx.new(|cx| {
            ZnTextInput::new("e.g. see ", cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let suffix_input = cx.new(|cx| {
            ZnTextInput::new("e.g. ; ch. 3", cx)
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
                        // Match Zotero's Quick Format workflow: pressing Enter with a search
                        // query (or an empty cluster) appends the top match and keeps the picker
                        // open for multi-citation clusters; pressing Enter on an empty search box
                        // once at least one item is selected inserts/copies the citation.
                        if !query.trim().is_empty() || this.integration_dialog.cluster.is_empty() {
                            let notes_only = this.integration_dialog.is_note;
                            let next_match = {
                                let st = this.state.read(cx);
                                let filtered = filter_library_items(&st.items, &query, notes_only);
                                filtered
                                    .iter()
                                    .find(|item| {
                                        !this
                                            .integration_dialog
                                            .cluster
                                            .iter()
                                            .any(|c| c.key.as_deref() == Some(item.key.as_str()))
                                    })
                                    .or_else(|| filtered.first())
                                    .copied()
                                    .cloned()
                            };
                            if let Some(item) = next_match {
                                this.integration_dialog.add_library_item(&item, cx);
                                if this.integration_dialog.is_universal() {
                                    let state = this.state.clone();
                                    this.integration_dialog.sync_universal_cluster(&state, cx);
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
            is_note: false,
            unsorted: false,
            citation_style_label: String::new(),
            editing_existing: false,
            cluster: Vec::new(),
            active_cluster_idx: None,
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
                let ph = if kind == UNIVERSAL_CITE_DIALOG_KIND {
                    "Search library to copy a citation anywhere (Alt+1..5 switches format)…"
                } else if self.is_note {
                    "Search notes by title or text…"
                } else {
                    "Search library by title, author, year, or citation key…"
                };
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
                    inp.set_placeholder("Filter citation styles (APA, Vancouver, IEEE, Chicago…)", cx);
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

    fn add_library_item(&mut self, item: &ItemSummary, cx: &mut Context<IntegrationDialogView>) {
        if let Some(existing_pos) = self
            .cluster
            .iter()
            .position(|c| c.key.as_deref() == Some(item.key.as_str()))
        {
            self.select_cluster_item(existing_pos, cx);
            return;
        }
        let cluster_item = ClusterItem {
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
        self.cluster.push(cluster_item);
        self.active_cluster_idx = Some(self.cluster.len() - 1);
        self.sync_active_item_inputs(cx);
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
        self.sync_active_item_inputs(cx);
    }

    pub(crate) fn clear_selection_and_query(&mut self, cx: &mut Context<IntegrationDialogView>) {
        self.cluster.clear();
        self.active_cluster_idx = None;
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
                        "Citation insert failed",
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
                            "Citation copy failed",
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
            "Citation Manager"
        } else if self.integration_dialog.is_note {
            "Insert Note"
        } else if self.integration_dialog.editing_existing {
            "Edit Citation"
        } else {
            "Add Citation"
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
                                .h(px(26.))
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
                                        .child("Refresh Clipboard"),
                                ),
                        )
                        .child(
                            div()
                                .id("cite-picker-pin-btn")
                                .debug_selector(|| "cite-picker-pin-btn".into())
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .h(px(26.))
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
                                        .child(if universal_pinned { "Pinned" } else { "Pin" }),
                                ),
                        )
                        .child(
                            div()
                                .id("cite-picker-edge-sidebar-btn")
                                .debug_selector(|| "cite-picker-edge-sidebar-btn".into())
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .h(px(26.))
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
                                        .child("Dock"),
                                ),
                        )
                        .child(
                            div()
                                .id("cite-picker-settings-btn")
                                .debug_selector(|| "cite-picker-settings-btn".into())
                                .tooltip(cite_settings_tooltip("Citation Manager settings"))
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
        let notes_only = self.integration_dialog.is_note;
        let matches: Vec<ItemSummary> = {
            let st = self.state.read(cx);
            filter_library_items(&st.items, &query, notes_only)
                .into_iter()
                .cloned()
                .collect()
        };

        let subtitle = if is_universal {
            format!(
                "Copy citations directly to your clipboard ({} style · Alt+1–5 or Tab to switch format).",
                if self.integration_dialog.citation_style_label.is_empty() {
                    "APA"
                } else {
                    self.integration_dialog.citation_style_label.as_str()
                }
            )
        } else if self.integration_dialog.citation_style_label.is_empty() {
            "Search your library and click items to add them to this citation.".to_owned()
        } else {
            format!(
                "Search your library to cite ({} style).",
                self.integration_dialog.citation_style_label
            )
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .when(self.standalone, |d| d.flex_1().min_h_0())
            .child(header_el)
            .child(dialog_description(&subtitle, theme));

        // Universal mode: compact segmented output-format pill bar (Alt+1..5 or Tab)
        if is_universal {
            let active_fmt = self.integration_dialog.universal_format;
            let pill_hover = with_alpha(theme.primary, 0.08);
            let mut pills = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .w_full()
                .rounded(px(8.))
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
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(is_sel, |d| {
                            d.bg(theme.background)
                                .border_1()
                                .border_color(theme.primary_line)
                        })
                        .when(!is_sel, |d| d.hover(move |s| s.bg(pill_hover)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_universal_format(fmt, cx);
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
                                .child(fmt.label()),
                        )
                        .child(
                            div()
                                .text_size(px(10. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(SharedString::from(format!("⌥{}", fmt.shortcut_digit()))),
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
                                .child(SharedString::from(format!("Copied! — {copied_preview}"))),
                        ),
                );
            }
        }

        // Selected citation cluster chips
        if !self.integration_dialog.cluster.is_empty() {
            let active_idx = self.integration_dialog.active_cluster_idx;
            let chip_close_hover = with_alpha(theme.foreground, 0.08);
            let mut chips = div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .w_full()
                .rounded(px(8.))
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
                        .h(px(26.))
                        .pl(px(8.))
                        .pr(px(4.))
                        .rounded(px(6.))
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
                                .max_w(px(220.))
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
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(chip_close_hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.integration_dialog.remove_cluster_item(idx, cx);
                                    if this.integration_dialog.is_universal() {
                                        let state = this.state.clone();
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

        // Search box
        col = col.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(div().flex_1().child(self.integration_dialog.search_input.clone())),
        );

        // Library matches list (up to 40); flex-grows to fill compact floating window cleanly.
        let hover_bg = with_alpha(theme.primary, 0.08);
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
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(with_alpha(theme.background, if self.standalone { 0.78 } else { 1.0 }))
            .p(px(4.))
            .pr(px(10.));

        if matches.is_empty() {
            list = list.child(
                div()
                    .px(px(10.))
                    .py(px(18.))
                    .text_size(px(12.5 * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(if query.trim().is_empty() {
                        "No items in the current library view."
                    } else {
                        "No matching items found."
                    }),
            );
        } else {
            for (idx, item) in matches.iter().enumerate() {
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
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(already_added, |d| d.bg(theme.primary_soft))
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.integration_dialog.add_library_item(&item_clone, cx);
                            if this.integration_dialog.is_universal() {
                                let state = this.state.clone();
                                this.integration_dialog.sync_universal_cluster(&state, cx);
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

        // Quick fields for the active cluster item
        if let Some(active_idx) = self.integration_dialog.active_cluster_idx {
            if let Some(active_item) = self.integration_dialog.cluster.get(active_idx) {
                let suppress_author = active_item.suppress_author;
                let active_name = if active_item.title.trim().is_empty() {
                    active_item.chip_label()
                } else {
                    truncate_chars(active_item.title.trim(), 48)
                };
                col = col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme.border_soft)
                        .bg(theme.muted)
                        .p(px(10.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(SharedString::from(format!("Options for: {active_name}"))),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(8.))
                                .w_full()
                                .child(labeled_mini_input(
                                    "Page / Locator",
                                    self.integration_dialog.locator_input.clone(),
                                    theme,
                                ))
                                .child(labeled_mini_input(
                                    "Prefix",
                                    self.integration_dialog.prefix_input.clone(),
                                    theme,
                                ))
                                .child(labeled_mini_input(
                                    "Suffix",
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
                                        .child("Suppress author"),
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
        }

        let count = self.integration_dialog.cluster.len();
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
                    .rounded(px(6.))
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
                                    .child("Copied · Ready to paste"),
                            ),
                    ),
            );
        }

        let primary_label = if self.integration_dialog.editing_existing {
            "Update Citation"
        } else {
            "Insert Citation"
        };
        let status_text = match count {
            0 => "Select at least one item".to_owned(),
            1 if is_universal => "1 item · Ready to paste".to_owned(),
            n if is_universal => format!("{n} items · Ready to paste"),
            1 => "1 item selected".to_owned(),
            n => format!("{n} items selected"),
        };

        let mut action_buttons = div().flex().items_center().gap(px(8.)).child(
            button(
                "integration-citation-cancel",
                "Cancel",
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
                        "Copy",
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
                        "Insert",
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
            .rounded(px(8.))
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
                    .child("No citation styles match your filter."),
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
                        .rounded(px(6.))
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
                    .h(px(26.))
                    .items_center()
                    .rounded(px(6.))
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
            "Choose a citation style and language to start citing in this document."
        } else {
            "Choose the citation style and formatting options for this document."
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .when(self.standalone, |d| d.flex_1().min_h_0())
            .child(dialog_title("Document Preferences", theme))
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
                            .child("Language"),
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
                            .child("Display citations as"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .rounded(px(8.))
                            .bg(theme.muted)
                            .p(px(2.))
                            .child(
                                div()
                                    .id("integration-note-footnotes")
                                    .flex()
                                    .h(px(26.))
                                    .items_center()
                                    .rounded(px(6.))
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
                                            .child("Footnotes"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("integration-note-endnotes")
                                    .flex()
                                    .h(px(26.))
                                    .items_center()
                                    .rounded(px(6.))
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
                                            .child("Endnotes"),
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
                            .child("Automatically abbreviate journal titles"),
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
                            .child("Delay automatic citation updates"),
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
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "integration-prefs-cancel",
                            "Cancel",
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
                            "Save Preferences",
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
            "Confirm updating or inserting the bibliography in your document.".to_owned()
        } else {
            format!(
                "{included_count} reference{} included{}. Click an entry to omit or restore it.",
                if included_count == 1 { "" } else { "s" },
                if omitted_count > 0 {
                    format!(", {omitted_count} omitted")
                } else {
                    String::new()
                }
            )
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .when(self.standalone, |d| d.flex_1().min_h_0())
            .child(dialog_title("Edit Bibliography", theme))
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
                .rounded(px(8.))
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
                    format!("Reference {}", idx + 1)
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
                        .rounded(px(6.))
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
                                .rounded(px(4.))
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
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "integration-bib-cancel",
                        "Cancel",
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
                        "Update Bibliography",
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
            .child(dialog_title("Word Processor Request", theme))
            .child(dialog_description(
                &format!("Unsupported word processor dialog request ({kind})."),
                theme,
            ))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        button(
                            "integration-unknown-close",
                            "Cancel",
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

pub(crate) fn filter_library_items<'a>(
    items: &'a [ItemSummary],
    query: &str,
    notes_only: bool,
) -> Vec<&'a ItemSummary> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    let mut out = Vec::new();
    for item in items {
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
        out.insert(
            0,
            StyleOption {
                id: cur.clone(),
                title: cur,
                category: "author-date".to_owned(),
            },
        );
    }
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

fn style_category_label(cat: &str) -> &'static str {
    match cat {
        "numeric" => "Numeric",
        "note" => "Note",
        _ => "Author-Date",
    }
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

    CitationPayload {
        is_note,
        unsorted,
        style,
        items,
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
        assert_eq!(catalog[0].id, "custom-med");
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
        assert_eq!((w_empty, h_empty), (580.0, 390.0));
        assert_eq!(
            integration_dialog_desired_size(UNIVERSAL_CITE_DIALOG_KIND, true, false),
            (580.0, 560.0)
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
        assert_eq!((add_w, add_h), (560.0, 340.0));

        let (edit_t, edit_w, edit_h) = integration_dialog_window_spec("citation", true, false);
        assert_eq!(edit_t, "Zinc — Edit Citation");
        assert_eq!((edit_w, edit_h), (560.0, 510.0));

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
            (560.0, 340.0)
        );
        assert_eq!(
            integration_dialog_desired_size("citation", true, false),
            (560.0, 510.0)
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
}
