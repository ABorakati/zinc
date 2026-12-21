use std::cell::RefCell;
use std::collections::HashMap;

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, AppContext, AsyncApp, ClipboardItem, Context, Entity, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, MouseButton, ParentElement, PathPromptOptions, Render,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, div, px, relative, rgba,
};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, COLLECTION_ICONS, COLLECTION_PALETTE, CardDensity,
    CardTileMode, ConflictResolution, MenuAction, NotificationEntry, OpenMenu,
    PendingExternalAttachment, PendingUpdateNotificationAction, PopupMenuItem, SyncConflictChoice,
    SyncState, TOAST_VISIBLE_LIMIT, ToastKind, ToastMessage, UpdateNotificationPhase, ViewMode,
    notifications_now_ms, palette_hex, parse_date_ms,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button,
    collection_folder_color, divider, glow_layer_rounded, hot_call, icon,
    is_web_snapshot_content_type, item_type_icon, parse_hex_color, toggle_switch, with_alpha,
};

use crate::RemoveTagColorTarget;

mod add_items_dialog;
pub mod edge_cite_sidebar;
pub(crate) mod integration_dialog;
mod reference_update_dialog;
mod trash_confirm_dialog;
mod whats_new;

pub use edge_cite_sidebar::{
    EDGE_CITE_HANDLE_H, EDGE_CITE_HANDLE_W, EDGE_CITE_SIDEBAR_W, EdgeCiteHandleView,
    EdgeCiteSidebarView,
};
#[cfg(not(target_arch = "wasm32"))]
mod plugin_install;
#[cfg(not(target_arch = "wasm32"))]
mod plugin_host_dialogs;
#[cfg(not(target_arch = "wasm32"))]
use plugin_install::PluginInstallPrompt;
use crate::duplicates_merge_pane::DuplicatesMergePane;
#[cfg(not(target_arch = "wasm32"))]
use crate::export_full_dialog::ExportFullDialog;

/// Quiet Paper / Zotero 9-color tag swatch palette.
const TAG_PALETTE: &[(&str, &str)] = &[
    ("Red", "#FF6666"),
    ("Orange", "#FF8C19"),
    ("Gray", "#999999"),
    ("Green", "#5FB236"),
    ("Teal", "#009980"),
    ("Blue", "#2EA8E5"),
    ("Navy", "#576DD9"),
    ("Purple", "#A28AE5"),
    ("Plum", "#A6507B"),
];

/// Debug selectors of the toast stack slots, so tests can prove the stack cap (one per slot).
const TOAST_DEBUG_SELECTORS: [&str; TOAST_VISIBLE_LIMIT] =
    ["overlay-toast-0", "overlay-toast-1", "overlay-toast-2"];

const NEW_ITEM_TYPES: &[(&str, &str)] = &[
    ("journalArticle", "Journal Article"),
    ("book", "Book"),
    ("bookSection", "Book Section"),
    ("conferencePaper", "Conference Paper"),
    ("webpage", "Web Page"),
    ("preprint", "Preprint"),
    ("thesis", "Thesis"),
    ("report", "Report"),
];

const IMPORT_FORMATS: &[(&str, &str)] = &[
    ("auto", "Auto"),
    ("bibtex", "BibTeX"),
    ("ris", "RIS"),
    ("csljson", "CSL-JSON"),
    ("endnote-xml", "EndNote XML"),
    ("enw", "EndNote (.enw)"),
    ("csv", "CSV"),
    ("rdf", "Zotero RDF"),
    ("pubmed-nbib", "PubMed (.nbib)"),
    ("mods", "MODS"),
    ("sqlite", "Zotero Library"),
    ("mendeley", "Mendeley Desktop"),
    ("endnote", "EndNote (.enl/.enlx)"),
    ("citavi", "Citavi (.ctv6)"),
    ("papers3", "Papers 3 (.papers3)"),
];

const ZOTERO_OAUTH_KEY_URL: &str =
    "https://www.zotero.org/settings/keys/new?name=Zinc&library_access=1&notes_access=1&write_access=1&all_groups=write";

const SYNC_CONFLICT_POLICIES: &[(SyncConflictChoice, &str, &str)] = &[
    (
        SyncConflictChoice::Ask,
        "Ask",
        "Prompt before overwriting when both local and cloud items changed.",
    ),
    (
        SyncConflictChoice::Local,
        "Keep Local",
        "Prefer your local Zinc edits whenever a sync conflict occurs.",
    ),
    (
        SyncConflictChoice::Remote,
        "Keep Remote",
        "Prefer the Zotero cloud version whenever a sync conflict occurs.",
    ),
    (
        SyncConflictChoice::Both,
        "Keep Both",
        "Preserve both conflicting revisions as separate library copies.",
    ),
];

#[cfg(target_arch = "wasm32")]
const EXPORT_FORMATS: &[(&str, &str, &str)] = &[
    ("bibtex", "BibTeX", "bib"),
    ("betterbibtex", "Better BibTeX", "bib"),
    ("ris", "RIS", "ris"),
    ("csljson", "CSL-JSON", "json"),
    ("csv", "CSV", "csv"),
];

pub struct OverlayHostView {
    pub(crate) state: Entity<AppState>,
    identifier_resolving: bool,
    pub(crate) dialog_input: Entity<ZnTextInput>,
    identifier_input: Entity<ZnTextInput>,
    secondary_input: Entity<ZnTextInput>,
    tertiary_input: Entity<ZnTextInput>,
    tabs_switcher_input: Entity<ZnTextInput>,
    last_tabs_switcher_open: bool,
    needs_tabs_switcher_focus: bool,
    pub(crate) last_dialog_tag: Option<String>,
    pub(crate) needs_input_focus: bool,
    new_item_type: String,
    import_format: String,
    pending_import_format: Option<String>,
    #[cfg(target_arch = "wasm32")]
    export_format: String,
    #[cfg(not(target_arch = "wasm32"))]
    export_dialog: Option<(String, Entity<ExportFullDialog>)>,
    doc_scanner_dialog: Option<Entity<crate::doc_scanner_dialog::DocumentScannerDialog>>,
    pub(crate) advanced_search: crate::advanced_search::AdvancedSearchState,
    integration_dialog_view: Entity<integration_dialog::IntegrationDialogView>,
    suppress_integration_dialog: bool,
    col_style_tab: String,
    selected_dup_group: usize,
    selected_dup_master: Option<String>,
    /// Active step of the 4-step first-run onboarding wizard.
    pub(crate) first_run_step: crate::first_run::FirstRunStep,
    /// Summary of the library opened or created in step 1 (e.g. file path).
    pub(crate) first_run_library_summary: Option<String>,
    /// Selected release index inside the What's New modal.
    pub(crate) whats_new_selected_idx: usize,
    /// The merge pane view, created the first time the dialog draws it.
    duplicates_pane: RefCell<Option<Entity<DuplicatesMergePane>>>,
    pub(crate) zotero_oauth_started: bool,
    /// Redraws the open Sync Status dialog so "5 minutes ago" keeps counting.
    sync_status_tick: Option<gpui::Task<()>>,
    plugin_dialog_tabs: HashMap<String, String>,
    plugin_dialog_accordions: HashMap<String, bool>,
    plugin_dialog_selects: HashMap<String, String>,
    plugin_dialog_toggles: HashMap<String, bool>,
    plugin_dialog_sliders: HashMap<String, f32>,
    confirm_uninstall_plugin: Option<String>,
    force_split_plugin_picker: bool,
    #[cfg(not(target_arch = "wasm32"))]
    plugin_install: Option<PluginInstallPrompt>,
    /// The popup menu's scroll position (a long menu scrolls inside the window).
    menu_scroll: gpui::ScrollHandle,
    /// The entries pinned below the scrolling part of a long menu, and the index of the first.
    menu_footer: gpui::ScrollHandle,
    menu_pinned_from: std::cell::Cell<usize>,
    /// Which menu the scroll position belongs to: a new menu starts at the top.
    menu_identity: std::cell::Cell<u64>,
    /// The highlighted entry the scroll position last made visible.
    menu_revealed: std::cell::Cell<Option<usize>>,
    /// The edge chevron the mouse is on keeps scrolling: -1 up, 1 down, 0 none.
    menu_auto_dir: i8,
    menu_auto_gen: u64,
    /// Where the mouse was last seen over the popup menu (NaN: not yet).
    menu_mouse_at: std::cell::Cell<(f32, f32)>,
    /// Per-level scroll handles, identities and revealed highlights for cascading popout submenus.
    submenu_scrolls: Vec<gpui::ScrollHandle>,
    submenu_identities: Vec<u64>,
    submenu_revealed: Vec<Option<usize>>,
    /// Placed rectangles of the root menu and each open cascading submenu from the last render.
    menu_panel_placements: RefCell<Vec<zn_ui_state::MenuPlacement>>,
}

impl OverlayHostView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let dialog_input = cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));
        let identifier_input = cx.new(|cx| {
            ZnTextInput::new("", cx)
                .with_bordered()
                .with_multiline()
                .with_font_size(13.)
        });
        let secondary_input =
            cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));
        let tertiary_input =
            cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));
        let tabs_switcher_input = cx.new(|cx| {
            ZnTextInput::new("Switch to open tab or reopen closed tab…", cx)
                .with_bordered()
                .with_font_size(13.)
        });

        cx.observe(&state, |this, state_entity, cx| {
            zn_ui_theme::hot_call(|| {
                let (dialog, dup_first_master, zotero_user, webdav_url, tabs_switcher_open) = {
                    let st = state_entity.read(cx);
                    (
                        st.open_dialog.clone(),
                        st.duplicate_groups
                            .first()
                            .and_then(|g| g.keys.first().cloned()),
                        st.service_status
                            .zotero_username
                            .clone()
                            .unwrap_or_default(),
                        st.service_status.webdav_url.clone().unwrap_or_default(),
                        st.tabs_switcher_open,
                    )
                };
                if tabs_switcher_open && !this.last_tabs_switcher_open {
                    this.tabs_switcher_input.update(cx, |inp, cx| {
                        inp.set_text("", cx);
                    });
                    this.needs_tabs_switcher_focus = true;
                } else if !tabs_switcher_open && this.last_tabs_switcher_open {
                    this.needs_tabs_switcher_focus = false;
                }
                this.last_tabs_switcher_open = tabs_switcher_open;
                let tag = dialog.as_ref().map(dialog_identity_tag);
                if this.last_dialog_tag != tag {
                    this.last_dialog_tag = tag;
                    this.sync_status_tick = matches!(dialog, Some(ActiveDialog::SyncStatus))
                        .then(|| redraw_every(std::time::Duration::from_secs(15), cx));
                    match dialog {
                        Some(ActiveDialog::NewCollection { initial, .. }) => {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Collection name", cx);
                                inp.set_text(initial, cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::RenameCollection { current, .. }) => {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Collection name", cx);
                                inp.set_text(current, cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::NewItem { item_type }) => {
                            this.new_item_type = item_type;
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Item title", cx);
                                inp.set_text("", cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::AddByIdentifier) => {
                            this.identifier_resolving = false;
                            this.identifier_input.update(cx, |inp, cx| {
                                inp.set_placeholder("DOI, ISBN, PMID, PMCID, arXiv ID, or web address", cx);
                                inp.set_text("", cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::ImportFile) => {
                            let fmt = this
                                .pending_import_format
                                .take()
                                .unwrap_or_else(|| "auto".into());
                            let placeholder = import_placeholder_for_format(&fmt);
                            this.import_format = fmt;
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder(placeholder, cx);
                                inp.set_text("", cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::ExportLibrary { .. }) => {
                            #[cfg(target_arch = "wasm32")]
                            {
                                this.export_format = "bibtex".into();
                            }
                            #[cfg(not(target_arch = "wasm32"))]
                            {
                                this.export_dialog = None;
                            }
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Destination path (e.g. zinc-export.bib)", cx);
                                inp.set_text("zinc-export.bib", cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::DocumentScanner) => {
                            this.doc_scanner_dialog = None;
                        }
                        Some(ActiveDialog::SavedSearchBuilder) => {
                            crate::advanced_search::open_new(&mut this.advanced_search, &state_entity, cx);
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Saved search name", cx);
                                inp.set_text("", cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::EditSavedSearch { key }) => {
                            let def = state_entity.read(cx).saved_search_def(&key).cloned();
                            let name = crate::advanced_search::edit_name(def.as_ref());
                            crate::advanced_search::open_edit(
                                &mut this.advanced_search,
                                &key,
                                def,
                                &state_entity,
                                cx,
                            );
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Saved search name", cx);
                                inp.set_text(name, cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::RenameSavedSearch { current, .. }) => {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Saved search name", cx);
                                inp.set_text(current, cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::RenameTag { tag }) => {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("New tag name", cx);
                                inp.set_text(tag, cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::MergeTag { .. }) => {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Target tag name", cx);
                                inp.set_text("", cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::CollectionStylePicker { tab, .. }) => {
                            this.col_style_tab = if tab.is_empty() { "color".into() } else { tab };
                            this.needs_input_focus = false;
                        }
                        Some(ActiveDialog::NewCollectionSection { .. }) => {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Section name", cx);
                                inp.set_text("", cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::RenameCollectionSection { name }) => {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Section name", cx);
                                inp.set_text(name, cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::RenameAttachmentFile { current_name, .. }) => {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("New file name", cx);
                                inp.set_text(current_name, cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::DuplicateMerge) => {
                            this.selected_dup_group = 0;
                            this.selected_dup_master = dup_first_master;
                            this.needs_input_focus = false;
                        }
                        Some(ActiveDialog::PluginManager) => {
                            this.confirm_uninstall_plugin = None;
                            this.needs_input_focus = false;
                        }
                        Some(ActiveDialog::PluginDialog { .. }) => {
                            this.plugin_dialog_tabs.clear();
                            this.plugin_dialog_accordions.clear();
                            this.plugin_dialog_selects.clear();
                            this.plugin_dialog_toggles.clear();
                            this.plugin_dialog_sliders.clear();
                            this.needs_input_focus = false;
                        }
                        Some(ActiveDialog::ZoteroSignIn) => {
                            this.zotero_oauth_started = false;
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Zotero API key (from zotero.org/settings/keys)", cx);
                                inp.set_text("", cx);
                            });
                            this.secondary_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Zotero username or user ID", cx);
                                inp.set_text(zotero_user, cx);
                            });
                            this.tertiary_input.update(cx, |inp, cx| {
                                inp.set_placeholder("https://webdav.example.com/zotero/ (optional)", cx);
                                inp.set_text(webdav_url, cx);
                            });
                            this.needs_input_focus = true;
                        }
                        Some(ActiveDialog::AddItems(add)) => {
                            // Only "Create Parent Item" has a text box; the other questions are buttons.
                            let wants_input =
                                matches!(add.prompt, zn_ui_state::AddItemsPrompt::CreateParent(_));
                            if wants_input {
                                this.dialog_input.update(cx, |inp, cx| {
                                    inp.set_placeholder("DOI, ISBN, PMID, PMCID or arXiv ID", cx);
                                    inp.set_text("", cx);
                                });
                            }
                            this.needs_input_focus = wants_input;
                        }
                        Some(ActiveDialog::FirstRun) => {
                            this.first_run_step = crate::first_run::FirstRunStep::Library;
                            this.first_run_library_summary = None;
                            this.zotero_oauth_started = false;
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder(
                                    "Paste Zotero API key (from zotero.org/settings/keys)",
                                    cx,
                                );
                                inp.set_text("", cx);
                            });
                            this.needs_input_focus = false;
                        }
                        Some(ActiveDialog::WhatsNew) => {
                            this.whats_new_selected_idx = whats_new::default_whats_new_selected_idx();
                            this.needs_input_focus = false;
                        }
                        Some(ActiveDialog::IntegrationDialog(pending_dlg)) => {
                            if !this.suppress_integration_dialog {
                                this.needs_input_focus =
                                    matches!(pending_dlg.kind.as_str(), "citation" | zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND | "prefs");
                            } else {
                                this.needs_input_focus = false;
                            }
                        }
                        _ => {
                            this.needs_input_focus = false;
                        }
                    }
                }
                if this.identifier_resolving {
                    let still_open = matches!(
                        this.state.read(cx).open_dialog,
                        Some(ActiveDialog::AddByIdentifier)
                    );
                    if !still_open {
                        this.identifier_resolving = false;
                    } else if this.state.read(cx).add_identifier_progress().is_none() {
                        this.identifier_resolving = false;
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            cx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();

        cx.subscribe(
            &dialog_input,
            |this, _input, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                    TextInputEvent::Cancel => this.close_dialog(cx),
                    TextInputEvent::Changed(_) => cx.notify(),
                })
            },
        )
        .detach();

        cx.subscribe(
            &identifier_input,
            |this, _input, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                    TextInputEvent::Cancel => this.close_dialog(cx),
                    TextInputEvent::Changed(_) => cx.notify(),
                })
            },
        )
        .detach();

        cx.subscribe(
            &secondary_input,
            |this, _input, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                    TextInputEvent::Cancel => this.close_dialog(cx),
                    TextInputEvent::Changed(_) => cx.notify(),
                })
            },
        )
        .detach();

        cx.subscribe(
            &tertiary_input,
            |this, _input, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                    TextInputEvent::Cancel => this.close_dialog(cx),
                    TextInputEvent::Changed(_) => cx.notify(),
                })
            },
        )
        .detach();

        cx.subscribe(
            &tabs_switcher_input,
            |this, _input, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Submit(_) => this.activate_first_tabs_switcher_match(cx),
                    TextInputEvent::Cancel => {
                        this.state.update(cx, |st, cx| st.close_tabs_switcher(cx));
                    }
                    TextInputEvent::Changed(_) => cx.notify(),
                })
            },
        )
        .detach();

        let integration_dialog_view =
            cx.new(|cx| integration_dialog::IntegrationDialogView::new(state.clone(), false, cx));
        let initial_dialog = state.read(cx).open_dialog.clone();
        let (last_dialog_tag, needs_input_focus) = match initial_dialog {
            Some(ActiveDialog::IntegrationDialog(ref pending_dlg)) => {
                let tag = initial_dialog.as_ref().map(dialog_identity_tag);
                let focus = matches!(
                    pending_dlg.kind.as_str(),
                    "citation" | zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND | "prefs"
                );
                (tag, focus)
            }
            Some(ActiveDialog::FirstRun) => {
                dialog_input.update(cx, |inp, cx| {
                    inp.set_placeholder(
                        "Paste Zotero API key (from zotero.org/settings/keys)",
                        cx,
                    );
                    inp.set_text("", cx);
                });
                (Some("first-run".into()), false)
            }
            _ => (None, false),
        };

        Self {
            state,
            dialog_input,
            identifier_input,
            secondary_input,
            tertiary_input,
            tabs_switcher_input,
            last_tabs_switcher_open: false,
            needs_tabs_switcher_focus: false,
            last_dialog_tag,
            needs_input_focus,
            identifier_resolving: false,
            new_item_type: "journalArticle".into(),
            import_format: "auto".into(),
            pending_import_format: None,
            #[cfg(target_arch = "wasm32")]
            export_format: "bibtex".into(),
            #[cfg(not(target_arch = "wasm32"))]
            export_dialog: None,
            doc_scanner_dialog: None,
            advanced_search: crate::advanced_search::AdvancedSearchState::default(),
            integration_dialog_view,
            suppress_integration_dialog: false,
            col_style_tab: "color".into(),
            selected_dup_group: 0,
            selected_dup_master: None,
            first_run_step: crate::first_run::FirstRunStep::Library,
            first_run_library_summary: None,
            whats_new_selected_idx: 0,
            duplicates_pane: RefCell::new(None),
            zotero_oauth_started: false,
            sync_status_tick: None,
            plugin_dialog_tabs: HashMap::new(),
            plugin_dialog_accordions: HashMap::new(),
            plugin_dialog_selects: HashMap::new(),
            plugin_dialog_toggles: HashMap::new(),
            plugin_dialog_sliders: HashMap::new(),
            confirm_uninstall_plugin: None,
            force_split_plugin_picker: false,
            #[cfg(not(target_arch = "wasm32"))]
            plugin_install: None,
            menu_scroll: gpui::ScrollHandle::new(),
            menu_footer: gpui::ScrollHandle::new(),
            menu_pinned_from: std::cell::Cell::new(usize::MAX),
            menu_identity: std::cell::Cell::new(0),
            menu_revealed: std::cell::Cell::new(None),
            menu_auto_dir: 0,
            menu_auto_gen: 0,
            menu_mouse_at: std::cell::Cell::new((f32::NAN, f32::NAN)),
            submenu_scrolls: Vec::new(),
            submenu_identities: Vec::new(),
            submenu_revealed: Vec::new(),
            menu_panel_placements: RefCell::new(Vec::new()),
        }
    }

    /// When enabled, `ActiveDialog::IntegrationDialog` is hosted in its own floating OS window
    /// by `zn-gpui-app` and suppressed from rendering inside the main library window.
    pub fn with_standalone_integration_dialog(mut self, enabled: bool) -> Self {
        self.suppress_integration_dialog = enabled;
        if enabled
            && matches!(
                self.last_dialog_tag.as_deref(),
                Some(t) if t.starts_with("integration-dialog:")
            )
        {
            self.needs_input_focus = false;
        }
        self
    }

    /// Force separate `.znplugin`/`.zip` file and folder browse buttons in the Plugin Manager
    /// dialog (used automatically when `!cx.can_select_mixed_files_and_dirs()` on Windows/Linux,
    /// and exposed for headless GPUI parity tests).
    pub fn with_split_plugin_picker(mut self, enabled: bool) -> Self {
        self.force_split_plugin_picker = enabled;
        self
    }

    /// Current step of the first-run onboarding wizard (primarily for UI tests).
    pub fn first_run_step(&self) -> crate::first_run::FirstRunStep {
        self.first_run_step
    }

    /// Cancels the open dialog, with the same rules as its Cancel button and Escape in its text
    /// box: the first-run wizard stays until a library is chosen, and a plugin or word processor
    /// that asked a question gets its "cancelled" answer.
    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.confirm_uninstall_plugin = None;
        let step = self.first_run_step;
        let mut close_first_run = false;
        self.state.update(cx, |st, cx| {
            if matches!(st.open_dialog, Some(ActiveDialog::FirstRun)) {
                // Step 1 requires choosing or opening a library; Steps 2–4 already have a library open.
                if step != crate::first_run::FirstRunStep::Library {
                    st.open_dialog = None;
                    st.refresh_integrations_status(true, cx);
                    close_first_run = true;
                    cx.notify();
                }
                return;
            }
            if let Some(ActiveDialog::IntegrationDialog(pending)) = st.open_dialog.clone() {
                st.answer_integration_dialog(&pending.id, &pending.secret, None, cx);
                return;
            }
            if matches!(st.open_dialog, Some(ActiveDialog::ReferenceUpdates)) {
                st.close_reference_updates(cx);
                return;
            }
            st.open_dialog = None;
            cx.notify();
        });
        if close_first_run {
            self.first_run_step = crate::first_run::FirstRunStep::Library;
            self.first_run_library_summary = None;
        }
    }

    fn browse_install_plugin(&mut self, files: bool, directories: bool, cx: &mut Context<Self>) {
        let prompt = match (files, directories) {
            (true, false) => "Select a Zinc plugin package (.znplugin, .zip)",
            (false, true) => "Select a Zinc plugin folder",
            _ => "Select a Zinc plugin package (.znplugin, .zip) or plugin folder",
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        this.confirm_uninstall_plugin = None;
                        // The browser edition has no install prompt: it installs at once.
                        #[cfg(target_arch = "wasm32")]
                        this.state.update(cx, |st, cx| {
                            let _ = st.install_plugin_from_path(&path, cx);
                        });
                        #[cfg(not(target_arch = "wasm32"))]
                        match this.state.read(cx).plan_plugin_install(&path) {
                            Ok(plan) => {
                                this.plugin_install = Some(PluginInstallPrompt::from_plan(plan));
                            }
                            Err(err) => {
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        "Could not review plugin",
                                        Some(err),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                            }
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn browse_import_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select file to import".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        let path_str = path.to_string_lossy().into_owned();
                        let detected = detect_import_format_from_path(&path, &this.import_format);
                        this.import_format = detected.to_owned();
                        let ph = import_placeholder_for_format(detected);
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder(ph, cx);
                            inp.set_text(path_str, cx);
                        });
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    #[cfg(target_arch = "wasm32")]
    fn browse_export_path(&mut self, cx: &mut Context<Self>) {
        let current = self.dialog_input.read(cx).text().trim().to_owned();
        let initial_dir = default_export_dir(&current);
        let suggested = export_suggested_filename(&self.export_format);
        let rx = cx.prompt_for_new_path(&initial_dir, Some(suggested));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    let path_str = path.to_string_lossy().into_owned();
                    this.dialog_input.update(cx, |inp, cx| {
                        inp.set_text(path_str, cx);
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn submit_active_dialog(&mut self, cx: &mut Context<Self>) {
        let dialog = self.state.read(cx).open_dialog.clone();
        let text = if matches!(dialog, Some(ActiveDialog::AddByIdentifier)) {
            self.identifier_input.read(cx).text().trim().to_owned()
        } else {
            self.dialog_input.read(cx).text().trim().to_owned()
        };

        match dialog {
            Some(ActiveDialog::NewCollection { parent_key, .. }) => {
                if text.is_empty() {
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_new_collection(&text, parent_key.as_deref(), cx);
                });
            }
            Some(ActiveDialog::RenameCollection { key, current }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != current {
                        st.rename_collection(&key, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::NewItem { .. }) => {
                let ty = self.new_item_type.clone();
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_new_item(&ty, &text, cx);
                });
            }
            Some(ActiveDialog::AddByIdentifier) => {
                if text.is_empty() || self.identifier_resolving {
                    return;
                }
                if !AppState::has_addable_identifiers(&text) {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Nothing to add",
                            Some(
                                "Enter a DOI, ISBN, PMID, PMCID, arXiv ID, or a web page address."
                                    .into(),
                            ),
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                self.identifier_resolving = true;
                self.state.update(cx, |st, cx| {
                    st.add_by_identifier_live(&text, cx);
                });
                if self.state.read(cx).add_identifier_progress().is_none() {
                    self.identifier_resolving = false;
                    self.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        cx.notify();
                    });
                } else {
                    cx.notify();
                }
            }
            Some(ActiveDialog::ImportFile) => {
                if text.is_empty() {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Enter a file path to import",
                            Some(
                                "Supports BibTeX, RIS, CSL-JSON, EndNote XML/.enw/.enl/.enlx, CSV, Zotero RDF, PubMed (.nbib), MODS, Zotero, Mendeley Desktop, Citavi, and Papers 3."
                                    .into(),
                            ),
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                let raw_fmt = self.import_format.clone();
                let resolved_path = resolve_import_path(&text, &raw_fmt);
                let backend_fmt = match raw_fmt.as_str() {
                    "sqlite" => "zotero_sqlite",
                    other => other,
                };
                if raw_fmt == "mendeley" && !std::path::Path::new(&resolved_path).is_file() {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Mendeley Desktop library not found",
                            Some(format!(
                                "Checked {resolved_path}. Select your Mendeley Desktop library file."
                            )),
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.import_from_path(&resolved_path, backend_fmt, cx);
                });
            }
            #[cfg(not(target_arch = "wasm32"))]
            Some(ActiveDialog::ExportLibrary { .. }) => {
                crate::export_full_dialog::submit(&self.export_dialog, cx);
            }
            #[cfg(target_arch = "wasm32")]
            Some(ActiveDialog::ExportLibrary { .. }) => {
                let dest = if text.is_empty() {
                    let ext = EXPORT_FORMATS
                        .iter()
                        .find(|(id, _, _)| *id == self.export_format)
                        .map(|(_, _, e)| *e)
                        .unwrap_or("bib");
                    format!("zinc-export.{ext}")
                } else {
                    text
                };
                let fmt = self.export_format.clone();
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.export_to_path(&dest, &fmt, cx);
                });
            }
            Some(ActiveDialog::SavedSearchBuilder) | Some(ActiveDialog::EditSavedSearch { .. }) => {
                let state = self.state.clone();
                self.advanced_search.submit(&text, &state, cx);
            }
            Some(ActiveDialog::RenameSavedSearch { key, current }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != current {
                        st.rename_saved_search(&key, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::RenameTag { tag }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != tag {
                        st.rename_tag(&tag, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::MergeTag { tag }) => {
                if text.is_empty() || text == tag {
                    self.state.update(cx, |st, cx| {
                        st.toast("Enter a different target tag name", None, ToastKind::Error, cx);
                    });
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.merge_tag(&tag, &text, cx);
                });
            }
            Some(ActiveDialog::NewCollectionSection {
                assign_collection_key,
            }) => {
                if text.is_empty() {
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_collection_section(&text, assign_collection_key.as_deref(), cx);
                });
            }
            Some(ActiveDialog::RenameCollectionSection { name }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != name {
                        st.rename_collection_section(&name, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::RenameAttachmentFile { keys, current_name }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if text.is_empty() {
                        st.toast("Rename cancelled", None, ToastKind::Info, cx);
                    } else if text != current_name {
                        st.execute_rename_attachment_file(keys, text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::AddItems(add)) => {
                if let zn_ui_state::AddItemsPrompt::CreateParent(p) = add.prompt {
                    if text.is_empty() {
                        return;
                    }
                    self.state.update(cx, |st, cx| {
                        st.create_parent_from_identifier(p.item_key, &text, cx)
                    });
                }
            }
            Some(ActiveDialog::ZoteroSignIn) => {
                let api_key = text;
                let webdav = self.tertiary_input.read(cx).text().trim().to_owned();
                if api_key.is_empty() {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Enter your Zotero API key",
                            Some("Create a key at zotero.org/settings/keys and paste it here.".into()),
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                // Clear the secret key from the input immediately after reading it.
                self.dialog_input.update(cx, |inp, cx| inp.set_text("", cx));
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.service_status.webdav_url = if webdav.is_empty() {
                        None
                    } else {
                        Some(webdav)
                    };
                    st.connect_zotero_sync_account(api_key, false, cx);
                    cx.notify();
                });
            }
            Some(ActiveDialog::FirstRun) => {
                if self.first_run_step == crate::first_run::FirstRunStep::Sync {
                    self.submit_first_run_zotero_key(cx);
                }
            }
            Some(ActiveDialog::DocumentScanner) => {
                crate::doc_scanner_dialog::submit(&self.doc_scanner_dialog, cx);
            }
            Some(ActiveDialog::IntegrationDialog(_)) => {
                if !self.suppress_integration_dialog {
                    self.integration_dialog_view
                        .update(cx, |view, cx| view.submit_dialog(cx));
                }
            }
            _ => {}
        }
    }

    fn execute_menu_item(&mut self, label: String, action: MenuAction, cx: &mut Context<Self>) {
        if matches!(action, MenuAction::Noop) {
            match label.as_str() {
                "Remove colour" => {
                    let target = cx
                        .try_global::<RemoveTagColorTarget>()
                        .and_then(|g| g.0.clone());
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        if let Some(tag) = target {
                            st.set_tag_color(&tag, None, cx);
                        } else {
                            cx.notify();
                        }
                    });
                    return;
                }
                "Library" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.active_tab = ActiveTab::Library;
                        cx.notify();
                    });
                    return;
                }
                "List view" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.set_view_mode(ViewMode::Cards, cx);
                    });
                    return;
                }
                "Classic table" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.set_view_mode(ViewMode::Table, cx);
                    });
                    return;
                }
                "Customize Cards…" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.open_dialog = Some(ActiveDialog::CustomizeCards);
                        cx.notify();
                    });
                    return;
                }
                _ => {}
            }
        }

        self.state.update(cx, |st, cx| {
            st.run_menu_action(action, cx);
        });
    }

    fn render_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        #[cfg(not(target_arch = "wasm32"))]
        self.state.update(cx, |st, cx| st.apply_plugin_ui_actions(cx));
        if self.needs_input_focus {
            self.needs_input_focus = false;
            let fh = if matches!(
                self.state.read(cx).open_dialog,
                Some(ActiveDialog::AddByIdentifier)
            ) {
                self.identifier_input.read(cx).focus_handle(cx)
            } else if matches!(
                self.state.read(cx).open_dialog,
                Some(ActiveDialog::IntegrationDialog(_))
            ) {
                self.integration_dialog_view.read(cx).input_focus_handle(cx)
            } else if matches!(
                self.state.read(cx).open_dialog,
                Some(ActiveDialog::SavedSearchBuilder)
            ) && !self.advanced_search.show_name_field()
            {
                self.advanced_search
                    .first_value_focus_handle(cx)
                    .unwrap_or_else(|| self.dialog_input.read(cx).focus_handle(cx))
            } else {
                self.dialog_input.read(cx).focus_handle(cx)
            };
            window.focus(&fh, cx);
        }

        if self.needs_tabs_switcher_focus {
            self.needs_tabs_switcher_focus = false;
            let fh = self.tabs_switcher_input.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
        }

        let theme = cx.global::<ThemeTokens>().clone();

        let (
            open_menu,
            raw_open_dialog,
            tabs_switcher_open,
            pending_group_attachment_confirm,
            toasts,
            notifications,
            tray_open,
            connector_notice,
            integrations_busy,
        ) = {
            let st = self.state.read(cx);
            (
                st.open_menu.clone(),
                st.open_dialog.clone(),
                st.tabs_switcher_open,
                st.pending_group_attachment_confirm.clone(),
                st.visible_toasts().to_vec(),
                st.notifications.clone(),
                st.notification_tray_open,
                st.connector_setup_notice.clone(),
                st.integrations_busy.clone(),
            )
        };
        let open_dialog = match raw_open_dialog {
            Some(ActiveDialog::IntegrationDialog(_)) if self.suppress_integration_dialog => None,
            other => other,
        };

        #[cfg(not(target_arch = "wasm32"))]
        let plugin_install_open = self.plugin_install.is_some();
        #[cfg(target_arch = "wasm32")]
        let plugin_install_open = false;
        #[cfg(not(target_arch = "wasm32"))]
        let plugin_dialogs = plugin_host_dialogs::layer(&self.state, window, cx);
        #[cfg(target_arch = "wasm32")]
        let plugin_dialogs: Option<gpui::Empty> = None;
        if open_menu.is_none() {
            // The next menu starts at the top, even when it holds the same entries.
            self.menu_identity.set(0);
        }
        if open_menu.is_none()
            && open_dialog.is_none()
            && !tabs_switcher_open
            && pending_group_attachment_confirm.is_none()
            && toasts.is_empty()
            && connector_notice.is_none()
            && !tray_open
            && !plugin_install_open
            && plugin_dialogs.is_none()
        {
            return div();
        }

        let mut root = div()
            .absolute()
            .inset_0()
            .font_family(theme.font_sans.clone());

        if let Some(menu) = open_menu {
            root = root.child(self.render_popup_menu(&menu, &theme, window, cx));
        }

        if let Some(dialog) = open_dialog {
            if matches!(&dialog, ActiveDialog::FirstRun) {
                // The first-run page fills the window: no library is open behind it yet.
                root = root.child(crate::first_run::render_first_run_page(self, &theme, cx));
            } else {
                root = root.child(self.render_dialog(&dialog, &theme, cx));
            }
        }
        if tabs_switcher_open {
            root = root.child(self.render_tabs_switcher(&theme, cx));
        }
        if let Some(pending) = pending_group_attachment_confirm {
            root = root.child(self.render_group_attachment_confirm(&pending, &theme, cx));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(prompt) = self.plugin_install.clone() {
            root = root.child(self.render_plugin_install_prompt(&prompt, &theme, cx));
        }

        root = root.children(plugin_dialogs);

        // Temporary toasts remain visible even while the tray is open.
        if tray_open {
            root = root.child(self.render_notification_tray(&notifications, &theme, cx));
        }
        if !toasts.is_empty() || connector_notice.is_some() {
            root = root.child(self.render_toasts(
                &toasts,
                connector_notice.as_ref(),
                integrations_busy.as_deref(),
                &theme,
                cx,
            ));
        }

        root
    }

    /// Keys for the open popup menu: arrows, Home and End move the highlight (the menu scrolls to
    /// keep it in view), Enter or Right opens the highlighted entry or popout submenu, Left closes
    /// the deepest popout submenu. Escape is the dismiss action. Returns whether the key was used.
    pub fn handle_menu_key(&mut self, ks: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        if self.state.read(cx).open_menu.is_none() {
            return false;
        }
        let m = &ks.modifiers;
        if m.control || m.platform || m.alt {
            return false;
        }
        if let Some(nav) = zn_ui_state::MenuNav::from_key(ks) {
            return self.state.update(cx, |st, cx| st.menu_navigate(nav, cx));
        }
        match ks.key.as_str() {
            "left" => self.state.update(cx, |st, cx| st.pop_menu_submenu(cx)),
            "right" => {
                let entry = self.state.read(cx).menu_highlighted_entry();
                if let Some((
                    depth,
                    idx,
                    _label,
                    MenuAction::Extra(zn_ui_state::ExtraAction::Enter(items)),
                )) = entry
                {
                    self.state
                        .update(cx, |st, cx| st.open_menu_submenu(depth, idx, items, true, cx));
                    true
                } else {
                    false
                }
            }
            "enter" | "space" => {
                let entry = self.state.read(cx).menu_highlighted_entry();
                match entry {
                    Some((
                        depth,
                        idx,
                        _label,
                        MenuAction::Extra(zn_ui_state::ExtraAction::Enter(items)),
                    )) => {
                        self.state.update(cx, |st, cx| {
                            st.open_menu_submenu(depth, idx, items, true, cx);
                        });
                        true
                    }
                    Some((_depth, _idx, label, action)) => {
                        self.execute_menu_item(label, action, cx);
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        }
    }

    /// Placed rectangles for the root popup menu (`[0]`) and every open cascading submenu
    /// (`[1..]`) from the last rendered frame.
    pub fn menu_panel_placements(&self) -> Vec<zn_ui_state::MenuPlacement> {
        self.menu_panel_placements.borrow().clone()
    }

    /// How far the popup menu is scrolled and how far it could scroll (pixels), as laid out in the
    /// last frame. Tests read it to check the highlighted entry is brought into view.
    pub fn menu_scroll_state(&self) -> (f32, f32) {
        (
            -f32::from(self.menu_scroll.offset().y),
            f32::from(self.menu_scroll.max_offset().y),
        )
    }

    /// The popup menu entry `index` (as in `OpenMenu::items`): its place and the visible part of
    /// the menu it sits in (the scrolling part, or the pinned footer), from the last frame, so
    /// tests can check the entry is on screen.
    pub fn menu_entry_bounds(
        &self,
        index: usize,
    ) -> Option<(gpui::Bounds<gpui::Pixels>, gpui::Bounds<gpui::Pixels>)> {
        let pinned_from = self.menu_pinned_from.get();
        if index >= pinned_from {
            let footer = &self.menu_footer;
            return Some((footer.bounds_for_item(index - pinned_from)?, footer.bounds()));
        }
        Some((self.menu_scroll.bounds_for_item(index)?, self.menu_scroll.bounds()))
    }

    /// Scroll the popup menu by `delta` pixels (positive moves down), within its limits.
    fn scroll_menu_by(&mut self, delta: f32, cx: &mut Context<Self>) -> bool {
        let offset = self.menu_scroll.offset();
        let max = f32::from(self.menu_scroll.max_offset().y).max(0.0);
        let y = (f32::from(offset.y) - delta).clamp(-max, 0.0);
        if (y - f32::from(offset.y)).abs() < 0.01 {
            return false;
        }
        self.menu_scroll.set_offset(gpui::point(offset.x, px(y)));
        cx.notify();
        true
    }

    /// Start (`dir` of 1 or -1) or stop (0) scrolling the popup menu while the mouse rests on an
    /// edge chevron.
    fn set_menu_auto_scroll(&mut self, dir: i8, cx: &mut Context<Self>) {
        if self.menu_auto_dir == dir {
            return;
        }
        self.menu_auto_dir = dir;
        self.menu_auto_gen += 1;
        if dir == 0 {
            return;
        }
        let generation = self.menu_auto_gen;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(16))
                .await;
            let keep = this
                .update(cx, |view, cx| {
                    zn_ui_theme::hot_call(|| {
                        view.menu_auto_gen == generation
                            && view.state.read(cx).open_menu.is_some()
                            && view.scroll_menu_by(f32::from(dir) * 7.0, cx)
                    })
                })
                .unwrap_or(false);
            if !keep {
                // Let the next visit to a chevron start again.
                let _ = this.update(cx, |view, _| {
                    if view.menu_auto_gen == generation {
                        view.menu_auto_dir = 0;
                    }
                });
                break;
            }
        })
        .detach();
    }

    fn render_popup_menu(
        &mut self,
        menu: &OpenMenu,
        theme: &ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use std::hash::{Hash, Hasher};

        let vp = window.viewport_size();
        let menu_w = zn_ui_state::menu_width(menu.width, &menu.items, theme.scale);
        let full_h = zn_ui_state::full_height(&menu.items, theme.scale);
        let place = zn_ui_state::place_menu(
            f32::from(menu.position.x),
            f32::from(menu.position.y),
            menu_w,
            full_h,
            (f32::from(vp.width), f32::from(vp.height)),
        );

        // A different menu (a submenu, or a new click) starts at the top with nothing revealed.
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        menu.items.len().hash(&mut hasher);
        for it in &menu.items {
            if let PopupMenuItem::Action { label, .. } = it {
                label.hash(&mut hasher);
            }
        }
        f32::from(menu.position.x).to_bits().hash(&mut hasher);
        f32::from(menu.position.y).to_bits().hash(&mut hasher);
        let identity = hasher.finish();
        if self.menu_identity.get() != identity {
            self.menu_identity.set(identity);
            self.menu_revealed.set(None);
            self.menu_auto_dir = 0;
            self.menu_mouse_at.set((f32::NAN, f32::NAN));
            self.menu_scroll.set_offset(gpui::point(px(0.), px(0.)));
        }

        // A menu that scrolls keeps its last group (the item menu's "More ›", the More submenu's
        // "Customise menu…") pinned below the scrolling part, so it never has to be scrolled to.
        let pin_from = place
            .scrolls
            .then(|| {
                menu.items
                    .iter()
                    .rposition(|it| matches!(it, PopupMenuItem::Separator))
            })
            .flatten()
            .filter(|&sep| sep > 0 && (1..=2).contains(&(menu.items.len() - sep - 1)))
            .unwrap_or(menu.items.len());
        self.menu_pinned_from.set(pin_from);
        let footer_h: f32 = menu.items[pin_from..]
            .iter()
            .map(|item| zn_ui_state::item_height(item, theme.scale))
            .sum();

        // Keep the arrow-key highlight in view: the first and last entries scroll to the very
        // ends, any other one by the least that shows it whole. A pinned entry is always shown.
        if self.menu_revealed.get() != menu.highlight {
            self.menu_revealed.set(menu.highlight);
            if let Some(at) = menu.highlight.filter(|&at| at < pin_from) {
                let actions: Vec<usize> = menu.items[..pin_from]
                    .iter()
                    .enumerate()
                    .filter_map(|(i, it)| matches!(it, PopupMenuItem::Action { .. }).then_some(i))
                    .collect();
                if actions.first() == Some(&at) {
                    self.menu_scroll.set_offset(gpui::point(px(0.), px(0.)));
                } else if actions.last() == Some(&at) {
                    self.menu_scroll.scroll_to_bottom();
                } else {
                    self.menu_scroll.scroll_to_item(at);
                }
            }
        }

        // What the scroll position says right now (one frame behind the layout).
        let scroll_y = f32::from(self.menu_scroll.offset().y);
        let measured_max = f32::from(self.menu_scroll.max_offset().y);
        let max_scroll = if measured_max > 0.5 {
            measured_max
        } else {
            (full_h - place.height).max(0.0)
        };
        let can_up = place.scrolls && scroll_y < -1.0;
        let can_down = place.scrolls && -scroll_y < max_scroll - 1.0;

        let accent = theme.glass.menu_row_hover;
        let destructive = theme.destructive;
        let has_lead = menu.items.iter().any(|it| match it {
            PopupMenuItem::Action {
                label,
                icon,
                checked,
                ..
            } => icon.is_some() || *checked || label.starts_with('‹'),
            _ => false,
        });

        // The pinned footer's height with its bottom padding (the menu's own 4 px padding moves
        // from the scrolling part to the footer), and the height the scrolling part gets.
        let footer_box = if footer_h > 0.0 { footer_h + 4.0 } else { 0.0 };
        let view_h = (place.height - 2.0 - footer_box).max(0.0);
        let mut scroller = div()
            .id("overlay-menu-scroll")
            .occlude()
            .flex()
            .flex_col()
            .w_full()
            .max_h(px(view_h))
            .overflow_y_scroll()
            .track_scroll(&self.menu_scroll)
            .pt(px(4.))
            .px(px(4.))
            .when(footer_h == 0.0, |d| d.pb(px(4.)))
            .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _, cx| {
                // The mouse took over from the keys (a menu that scrolls under a resting mouse
                // does not count: the pointer must really move).
                let at = (f32::from(ev.position.x), f32::from(ev.position.y));
                let last = this.menu_mouse_at.replace(at);
                if last.0.is_finite() && (at.0 - last.0).abs() + (at.1 - last.1).abs() > 2.0 {
                    this.state.update(cx, |st, cx| st.menu_clear_highlight(cx));
                }
            }));

        let root_open_child = menu.submenus.first().map(|s| s.parent_index);
        let rows = self.render_menu_rows(
            0,
            &menu.items,
            menu.highlight,
            root_open_child,
            has_lead,
            accent,
            destructive,
            theme,
            cx,
        );
        let mut footer = div()
            .id("overlay-menu-footer")
            .track_scroll(&self.menu_footer)
            .flex()
            .flex_col()
            .w_full()
            .px(px(4.))
            .pb(px(4.));
        for (idx, row) in rows.into_iter().enumerate() {
            if idx < pin_from {
                scroller = scroller.child(row);
            } else {
                footer = footer.child(row);
            }
        }

        let mut panel = div()
            .id("overlay-menu-panel")
            .occlude()
            .absolute()
            .left(px(place.left))
            .top(px(place.top))
            .w(px(place.width))
            .max_h(px(place.height))
            .rounded(px(10.))
            .border_1()
            .border_color(theme.glass.menu_border)
            .bg(theme.glass.menu)
            .shadow(theme.raised_shadow())
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(scroller)
            .when(pin_from < menu.items.len(), |d| d.child(footer));

        // A scrollbar, so a long menu visibly scrolls: a faint track and a solid thumb beside
        // the scrolling part.
        if place.scrolls && max_scroll > 0.5 {
            let track = (view_h - 8.0).max(20.0);
            let thumb_h = (track * view_h / (view_h + max_scroll)).clamp(24.0, track);
            let progress = (-scroll_y / max_scroll).clamp(0.0, 1.0);
            panel = panel
                .child(
                    div()
                        .absolute()
                        .right(px(2.))
                        .top(px(4.))
                        .w(px(6.))
                        .h(px(track))
                        .rounded_full()
                        .bg(with_alpha(theme.muted_foreground, 0.12)),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(2.))
                        .top(px(4. + (track - thumb_h) * progress))
                        .w(px(6.))
                        .h(px(thumb_h))
                        .rounded_full()
                        .bg(with_alpha(theme.muted_foreground, 0.7)),
                );
        }

        // A fade and a chevron at each edge that has more entries beyond it: hover scrolls that
        // way, a click jumps a page.
        let edge = |dir: i8, cx: &mut Context<Self>| {
            let up = dir < 0;
            let solid = theme.glass.menu;
            let clear = with_alpha(theme.glass.menu, 0.0);
            // Opaque at the edge, clear towards the entries.
            let fade = gpui::linear_gradient(
                if up { 180. } else { 0. },
                gpui::linear_color_stop(solid, 0.),
                gpui::linear_color_stop(clear, 1.),
            );
            let host = cx.entity();
            let host_hover = host.clone();
            let el = div()
                .id(if up {
                    "overlay-menu-more-up"
                } else {
                    "overlay-menu-more-down"
                })
                .absolute()
                .left(px(0.))
                .right(px(0.))
                .h(px(26.))
                .flex()
                .justify_center()
                .cursor_pointer()
                .bg(fade)
                .on_hover(move |hovered, _window, app| {
                    let dir = if *hovered { dir } else { 0 };
                    host_hover.update(app, |view, cx| view.set_menu_auto_scroll(dir, cx));
                })
                .on_click(move |_, _window, app| {
                    app.stop_propagation();
                    host.update(app, |view, cx| {
                        view.scroll_menu_by(f32::from(dir) * 150.0, cx);
                    });
                })
                .child(icon(
                    if up { "chevron-up" } else { "chevron-down" },
                    14.,
                    theme.muted_foreground,
                ));
            if up {
                el.items_start().top(px(0.))
            } else {
                el.items_end().bottom(px(footer_box))
            }
        };
        if can_up {
            panel = panel.child(edge(-1, cx));
        }
        if can_down {
            panel = panel.child(edge(1, cx));
        }

        let mut placements = Vec::with_capacity(1 + menu.submenus.len());
        placements.push(place);

        while self.submenu_scrolls.len() < menu.submenus.len() {
            self.submenu_scrolls.push(gpui::ScrollHandle::new());
            self.submenu_identities.push(0);
            self.submenu_revealed.push(None);
        }

        let mut submenu_panels: Vec<AnyElement> = Vec::with_capacity(menu.submenus.len());
        let mut prev_place = place;
        let mut prev_items: &[PopupMenuItem] = &menu.items;
        let mut prev_pin_from = pin_from;
        let mut prev_footer_box = footer_box;
        let mut prev_scroll_y = scroll_y;

        for (sub_idx, sub) in menu.submenus.iter().enumerate() {
            let depth = sub_idx + 1;
            let anchor_y = if sub.parent_index >= prev_pin_from {
                let footer_top = prev_place.top + prev_place.height - 1.0 - prev_footer_box;
                let off: f32 = prev_items
                    [prev_pin_from..sub.parent_index.min(prev_items.len())]
                    .iter()
                    .map(|item| zn_ui_state::item_height(item, theme.scale))
                    .sum();
                footer_top + off
            } else {
                let off: f32 = prev_items[..sub.parent_index.min(prev_items.len())]
                    .iter()
                    .map(|item| zn_ui_state::item_height(item, theme.scale))
                    .sum();
                let min_y = prev_place.top + zn_ui_state::MENU_TOP_INSET;
                let last_row = crate::grow(theme.scale, 30.0);
                let max_y = (prev_place.top + prev_place.height - last_row).max(min_y);
                (min_y + off + prev_scroll_y).clamp(min_y, max_y)
            };

            let sub_w = zn_ui_state::menu_width(sub.width, &sub.items, theme.scale);
            let sub_full_h = zn_ui_state::full_height(&sub.items, theme.scale);
            let sub_place = zn_ui_state::place_submenu(
                prev_place,
                anchor_y,
                sub_w,
                sub_full_h,
                (f32::from(vp.width), f32::from(vp.height)),
            );
            placements.push(sub_place);

            let mut sub_hasher = std::collections::hash_map::DefaultHasher::new();
            identity.hash(&mut sub_hasher);
            depth.hash(&mut sub_hasher);
            sub.parent_index.hash(&mut sub_hasher);
            sub.items.len().hash(&mut sub_hasher);
            for it in &sub.items {
                if let PopupMenuItem::Action { label, .. } = it {
                    label.hash(&mut sub_hasher);
                }
            }
            let sub_identity = sub_hasher.finish();
            if self.submenu_identities[sub_idx] != sub_identity {
                self.submenu_identities[sub_idx] = sub_identity;
                self.submenu_revealed[sub_idx] = None;
                self.submenu_scrolls[sub_idx].set_offset(gpui::point(px(0.), px(0.)));
            }

            if self.submenu_revealed[sub_idx] != sub.highlight {
                self.submenu_revealed[sub_idx] = sub.highlight;
                if let Some(at) = sub.highlight {
                    let actions: Vec<usize> = sub
                        .items
                        .iter()
                        .enumerate()
                        .filter_map(|(i, it)| {
                            matches!(it, PopupMenuItem::Action { .. }).then_some(i)
                        })
                        .collect();
                    if actions.first() == Some(&at) {
                        self.submenu_scrolls[sub_idx].set_offset(gpui::point(px(0.), px(0.)));
                    } else if actions.last() == Some(&at) {
                        self.submenu_scrolls[sub_idx].scroll_to_bottom();
                    } else {
                        self.submenu_scrolls[sub_idx].scroll_to_item(at);
                    }
                }
            }

            let sub_scroll_y = f32::from(self.submenu_scrolls[sub_idx].offset().y);
            let sub_measured_max = f32::from(self.submenu_scrolls[sub_idx].max_offset().y);
            let sub_max_scroll = if sub_measured_max > 0.5 {
                sub_measured_max
            } else {
                (sub_full_h - sub_place.height).max(0.0)
            };
            let sub_view_h = (sub_place.height - 2.0).max(0.0);
            let sub_has_lead = sub.items.iter().any(|it| match it {
                PopupMenuItem::Action {
                    label,
                    icon,
                    checked,
                    ..
                } => icon.is_some() || *checked || label.starts_with('‹'),
                _ => false,
            });
            let next_open_child = menu.submenus.get(depth).map(|s| s.parent_index);
            let sub_rows = self.render_menu_rows(
                depth,
                &sub.items,
                sub.highlight,
                next_open_child,
                sub_has_lead,
                accent,
                destructive,
                theme,
                cx,
            );

            let mut sub_scroller = div()
                .id(("overlay-submenu-scroll", sub_idx))
                .occlude()
                .flex()
                .flex_col()
                .w_full()
                .max_h(px(sub_view_h))
                .overflow_y_scroll()
                .track_scroll(&self.submenu_scrolls[sub_idx])
                .p(px(4.))
                .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _, cx| {
                    let at = (f32::from(ev.position.x), f32::from(ev.position.y));
                    let last = this.menu_mouse_at.replace(at);
                    if last.0.is_finite() && (at.0 - last.0).abs() + (at.1 - last.1).abs() > 2.0 {
                        this.state.update(cx, |st, cx| st.menu_clear_highlight(cx));
                    }
                }));
            for row in sub_rows {
                sub_scroller = sub_scroller.child(row);
            }

            let mut sub_panel = div()
                .id(("overlay-submenu-panel", sub_idx))
                .occlude()
                .absolute()
                .left(px(sub_place.left))
                .top(px(sub_place.top))
                .w(px(sub_place.width))
                .max_h(px(sub_place.height))
                .rounded(px(10.))
                .border_1()
                .border_color(theme.glass.menu_border)
                .bg(theme.glass.menu)
                .shadow(theme.raised_shadow())
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(sub_scroller);

            if sub_place.scrolls && sub_max_scroll > 0.5 {
                let track = (sub_view_h - 8.0).max(20.0);
                let thumb_h = (track * sub_view_h / (sub_view_h + sub_max_scroll)).clamp(24.0, track);
                let progress = (-sub_scroll_y / sub_max_scroll).clamp(0.0, 1.0);
                sub_panel = sub_panel
                    .child(
                        div()
                            .absolute()
                            .right(px(2.))
                            .top(px(4.))
                            .w(px(6.))
                            .h(px(track))
                            .rounded_full()
                            .bg(with_alpha(theme.muted_foreground, 0.12)),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(2.))
                            .top(px(4. + (track - thumb_h) * progress))
                            .w(px(6.))
                            .h(px(thumb_h))
                            .rounded_full()
                            .bg(with_alpha(theme.muted_foreground, 0.7)),
                    );
            }

            submenu_panels.push(sub_panel.into_any_element());
            prev_place = sub_place;
            prev_items = &sub.items;
            prev_pin_from = sub.items.len();
            prev_footer_box = 0.0;
            prev_scroll_y = sub_scroll_y;
        }

        *self.menu_panel_placements.borrow_mut() = placements;

        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("overlay-menu-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.update(cx, |st, cx| st.close_menu(cx));
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.update(cx, |st, cx| st.close_menu(cx));
                        }),
                    ),
            )
            .child(panel)
            .children(submenu_panels)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_menu_rows(
        &self,
        depth: usize,
        items: &[PopupMenuItem],
        highlight: Option<usize>,
        open_child_parent_index: Option<usize>,
        has_lead: bool,
        accent: Hsla,
        destructive: Hsla,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            match item {
                PopupMenuItem::Separator => {
                    rows.push(
                        div()
                            .my(px(4.))
                            .h(px(1.))
                            .w_full()
                            .flex_none()
                            .bg(theme.border)
                            .into_any_element(),
                    );
                }
                PopupMenuItem::Heading(text) => {
                    rows.push(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .px(px(8.))
                            // Exactly the height the menu was sized for (`item_height`), so
                            // the last entry is never cut off.
                            .h(px(zn_ui_state::item_height(item, theme.scale)))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child(text.clone()),
                            )
                            .into_any_element(),
                    );
                }
                PopupMenuItem::Action {
                    label,
                    icon: icon_name,
                    shortcut,
                    checked,
                    danger,
                    disabled,
                    action,
                } => {
                    let fg = if *danger {
                        theme.destructive
                    } else {
                        theme.popover_foreground
                    };
                    let hover_bg = if *danger {
                        with_alpha(destructive, 0.12)
                    } else {
                        accent
                    };
                    let pressed_bg = theme.glass.pressed_fill(hover_bg);
                    let row_glow = theme.glass.row_glow_shadows();
                    let pressed_shadows = theme.glass.pressed_shadows();
                    let highlighted =
                        highlight == Some(idx) || open_child_parent_index == Some(idx);

                    let mut row = div()
                        .id(("overlay-menu-item", depth * 10_000 + idx))
                        .flex()
                        .flex_none()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(5.))
                        .px(px(8.))
                        .h(px(zn_ui_state::item_height(item, theme.scale)))
                        .when(!*disabled, move |d| {
                            d.cursor_pointer()
                                .relative()
                                .hover(move |s| s.bg(hover_bg).shadow(row_glow))
                                .active(move |s| s.bg(pressed_bg).shadow(pressed_shadows))
                        })
                        .when(highlighted, move |d| d.bg(hover_bg))
                        .when(*disabled, |d| d.opacity(0.45));

                    if !*disabled {
                        if let MenuAction::Extra(zn_ui_state::ExtraAction::Enter(sub_items)) =
                            action
                        {
                            let hover_items = sub_items.clone();
                            let click_items = sub_items.clone();
                            row = row
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if *hovered {
                                        this.state.update(cx, |st, cx| {
                                            st.open_menu_submenu(
                                                depth,
                                                idx,
                                                hover_items.clone(),
                                                false,
                                                cx,
                                            );
                                        });
                                    }
                                }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.update(cx, |st, cx| {
                                        st.open_menu_submenu(
                                            depth,
                                            idx,
                                            click_items.clone(),
                                            false,
                                            cx,
                                        );
                                    });
                                }));
                        } else {
                            let act = action.clone();
                            let lbl = label.clone();
                            row = row
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if *hovered {
                                        this.state.update(cx, |st, cx| {
                                            st.close_submenus_after(depth, cx);
                                        });
                                    }
                                }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    // Never let closing the menu propagate or steal focus back from
                                    // a newly opened dialog input or inline editor.
                                    cx.stop_propagation();
                                    this.execute_menu_item(lbl.clone(), act.clone(), cx);
                                }));
                        }
                        row = row.child(glow_layer_rounded(theme, 5.));
                    }

                    let (display_label, effective_icon, has_submenu_chevron) =
                        menu_row_presentation(label, icon_name.as_deref());

                    if has_lead {
                        let mut lead = div()
                            .flex()
                            .size(px(14.))
                            .flex_none()
                            .items_center()
                            .justify_center();
                        if *checked {
                            lead = lead.child(icon("check", 14., fg));
                        } else if let Some(ic) = effective_icon {
                            let ic_color = if *danger {
                                theme.destructive
                            } else {
                                theme.muted_foreground
                            };
                            lead = lead.child(icon(ic, 14., ic_color));
                        }
                        row = row.child(lead);
                    }

                    row = row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13. * theme.scale))
                            .text_color(fg)
                            .child(display_label.to_owned()),
                    );

                    if let Some(sc) = shortcut {
                        row = row.child(
                            div()
                                .ml(px(16.))
                                .flex_none()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(with_alpha(fg, 0.6))
                                .whitespace_nowrap()
                                .child(sc.clone()),
                        );
                    }

                    if has_submenu_chevron {
                        let chevron_color = if *danger {
                            theme.destructive
                        } else {
                            theme.muted_foreground
                        };
                        row = row.child(
                            div()
                                .ml(px(8.))
                                .flex()
                                .size(px(14.))
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .child(icon("chevron-right", 14., chevron_color)),
                        );
                    }

                    rows.push(row.into_any_element());
                }
            }
        }
        rows
    }

    fn render_dialog(
        &mut self,
        dialog: &ActiveDialog,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let card_w: f32 = match dialog {
            ActiveDialog::TagColorPicker { .. } => 360.,
            ActiveDialog::MergeTag { .. } => 430.,
            ActiveDialog::CustomizeCards
            | ActiveDialog::NewItem { .. }
            | ActiveDialog::AddByIdentifier
            | ActiveDialog::RenameAttachmentFile { .. }
            | ActiveDialog::ConfirmMoveAttachments { .. }
            | ActiveDialog::ConfirmConvertToStored { .. } => 440.,
            ActiveDialog::ImportFile
            | ActiveDialog::ExportLibrary { .. }
            | ActiveDialog::CollectionStylePicker { .. } => 480.,
            ActiveDialog::ZoteroSignIn | ActiveDialog::SyncStatus => 490.,
            ActiveDialog::AddItems(_) => 460.,
            ActiveDialog::ShortcutHelp
            | ActiveDialog::DiagnosticReport
            | ActiveDialog::FirstRun
            | ActiveDialog::PluginDialog { .. } => 520.,
            ActiveDialog::DuplicateMerge | ActiveDialog::PluginManager => 540.,
            ActiveDialog::IntegrationDialog(pending) => match pending.kind.as_str() {
                "citation" => 560.,
                zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND => 580.,
                "prefs" => 540.,
                _ => 520.,
            },
            ActiveDialog::DocumentScanner => 560.,
            ActiveDialog::SavedSearchBuilder
            | ActiveDialog::EditSavedSearch { .. }
            | ActiveDialog::WhatsNew => 600.,
            ActiveDialog::ReferenceUpdates => 640.,
            _ => 400.,
        };

        let card_body = match dialog {
            ActiveDialog::NewCollection { parent_key, .. } => {
                let title = if parent_key.is_some() {
                    "New Subcollection"
                } else {
                    "New Collection"
                };
                self.render_input_dialog(
                    title,
                    Some("Enter a name for the new collection."),
                    "Create",
                    theme,
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::RenameCollection { .. } => self
                .render_input_dialog("Rename Collection", None, "Rename", theme, cx)
                .into_any_element(),
            ActiveDialog::NewItem { .. } => {
                self.render_new_item_dialog(theme, cx).into_any_element()
            }
            ActiveDialog::AddByIdentifier => self
                .render_add_by_identifier_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::TagColorPicker { tag } => self
                .render_tag_color_picker(tag, theme, cx)
                .into_any_element(),
            ActiveDialog::ConfirmEmptyTrash { count } => {
                let n = *count;
                let body = format!(
                    "{n} {} will be deleted permanently. This cannot be undone.",
                    if n == 1 { "item" } else { "items" }
                );
                self.render_confirm_dialog(
                    "Empty Trash?",
                    body,
                    "Empty Trash",
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.empty_trash(cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmDeleteCollection { key, name } => {
                let key = key.clone();
                self.render_confirm_dialog(
                    &format!("Delete collection \"{name}\"?"),
                    "The items inside are kept in your library; only the collection is removed."
                        .into(),
                    "Delete",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let k = key.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.delete_collection(&k, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmDeleteSavedSearch { key, name } => {
                let key = key.clone();
                self.render_confirm_dialog(
                    &format!("Delete saved search \"{name}\"?"),
                    "Its search conditions are removed for good. The items it finds stay in your library."
                        .into(),
                    "Delete",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let k = key.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.delete_saved_search(&k, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmDeleteTag { tag } => {
                let tag_name = tag.clone();
                self.render_confirm_dialog(
                    &format!("Delete tag \"{tag}\"?"),
                    "The tag will be removed from all matching items in your library.".into(),
                    "Delete Tag",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let t = tag_name.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.delete_tag(&t, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::TrashConfirm(action) => self
                .render_trash_confirm(action.clone(), theme, cx)
                .into_any_element(),
            ActiveDialog::AddItems(add) => self.render_add_items_dialog(add.clone(), theme, cx),
            ActiveDialog::ConfirmDeleteCollectionAndItems { key, name } => {
                let key = key.clone();
                self.render_confirm_dialog(
                    &format!("Delete collection \"{name}\" and items?"),
                    "The collection, its subcollections, and all items inside will be moved to Trash."
                        .into(),
                    "Delete Collection & Items",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let k = key.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.delete_collection_and_items(&k, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::CustomizeCards => {
                self.render_customize_cards_dialog(theme, cx).into_any_element()
            }
            ActiveDialog::ImportFile => self.render_import_dialog(theme, cx).into_any_element(),
            #[cfg(not(target_arch = "wasm32"))]
            ActiveDialog::ExportLibrary { scope } => {
                crate::export_full_dialog::show(&mut self.export_dialog, &self.state, scope, cx)
            }
            #[cfg(target_arch = "wasm32")]
            ActiveDialog::ExportLibrary { scope } => self
                .render_export_dialog(scope, theme, cx)
                .into_any_element(),
            ActiveDialog::SavedSearchBuilder | ActiveDialog::EditSavedSearch { .. } => {
                crate::advanced_search::render(
                    &self.advanced_search,
                    &self.dialog_input,
                    &self.state,
                    theme,
                    cx,
                )
            }
            ActiveDialog::RenameSavedSearch { .. } => self
                .render_input_dialog("Rename Saved Search", None, "Rename", theme, cx)
                .into_any_element(),
            ActiveDialog::RenameTag { tag } => self
                .render_input_dialog(
                    &format!("Rename tag \"{tag}\""),
                    Some("Updates all items carrying this tag in the current library."),
                    "Rename Tag",
                    theme,
                    cx,
                )
                .into_any_element(),
            ActiveDialog::MergeTag { tag } => self
                .render_merge_tag_dialog(tag, theme, cx)
                .into_any_element(),
            ActiveDialog::CollectionStylePicker { key, .. } => self
                .render_collection_style_picker_dialog(key, theme, cx)
                .into_any_element(),
            ActiveDialog::NewCollectionSection { .. } => self
                .render_input_dialog(
                    "New Collection Section",
                    Some("Organise top-level collections into collapsible sidebar sections."),
                    "Create Section",
                    theme,
                    cx,
                )
                .into_any_element(),
            ActiveDialog::RenameCollectionSection { name } => self
                .render_input_dialog(
                    &format!("Rename section \"{name}\""),
                    None,
                    "Rename",
                    theme,
                    cx,
                )
                .into_any_element(),
            ActiveDialog::ShortcutHelp => self
                .render_shortcut_help_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::WhatsNew => self.render_whats_new_modal(theme, cx),
            ActiveDialog::DiagnosticReport => self
                .render_diagnostic_report_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::FirstRun => self.render_first_run_dialog(theme, cx).into_any_element(),
            ActiveDialog::SyncStatus => self
                .render_sync_status_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::DuplicateMerge => self
                .render_duplicate_merge_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::PluginManager => self
                .render_plugin_manager_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::ZoteroSignIn => self
                .render_zotero_sign_in_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::PluginDialog {
                plugin_id,
                title,
                subtitle,
                tree_json,
            } => self
                .render_plugin_dialog(
                    plugin_id,
                    title,
                    subtitle.as_deref(),
                    tree_json,
                    theme,
                    cx,
                )
                .into_any_element(),
            ActiveDialog::ConfirmBulkEdit {
                title,
                body,
                label,
                keys,
                action,
            } => {
                let keys = keys.clone();
                let action = action.clone();
                self.render_confirm_dialog(
                    title,
                    body.clone(),
                    label,
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let keys = keys.clone();
                        let action = action.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.run_bulk_edit(&keys, action, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::DocumentScanner => {
                crate::doc_scanner_dialog::show(&mut self.doc_scanner_dialog, &self.state, cx)
            }
            ActiveDialog::IntegrationDialog(_) => {
                self.integration_dialog_view.clone().into_any_element()
            }
            ActiveDialog::ReferenceUpdates => {
                self.render_reference_update_dialog(theme, cx)
            }
            ActiveDialog::RenameAttachmentFile { .. } => div()
                .debug_selector(|| "dialog-rename-attachment-file".into())
                .w_full()
                .child(self.render_input_dialog(
                    "Rename Attachment File",
                    Some("Enter a new file name for this attachment."),
                    "Rename",
                    theme,
                    cx,
                ))
                .into_any_element(),
            ActiveDialog::ConfirmMoveAttachments {
                keys,
                target_dir,
                is_copy,
                summary,
            } => {
                let keys = keys.clone();
                let target_dir = target_dir.clone();
                let is_copy = *is_copy;
                let title = if is_copy { "Copy Files" } else { "Move Files" };
                let confirm_label = if is_copy { "Copy" } else { "Move" };
                self.render_attachment_confirm_dialog(
                    "dialog-confirm-move-attachments",
                    title,
                    summary.clone(),
                    confirm_label,
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let keys = keys.clone();
                        let target_dir = target_dir.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.execute_move_attachment_files(keys, target_dir, is_copy, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmConvertToStored { keys, summary } => {
                let keys = keys.clone();
                self.render_attachment_confirm_dialog(
                    "dialog-confirm-convert-to-stored",
                    "Convert Linked Files to Stored Files",
                    summary.clone(),
                    "Convert",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let keys = keys.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.execute_convert_attachments_to_stored(keys, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
        };

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .px(px(12.))
            .py(px(12.))
            // Dimmed click-away backdrop
            .child(
                div()
                    .id("overlay-dialog-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000044))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_dialog(cx);
                        }),
                    ),
            )
            // Centered modal card
            .child(
                div()
                    .id("overlay-dialog-card")
                    .occlude()
                    .relative()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(crate::grow(theme.scale, card_w.min(640.))))
                    .max_h_full()
                    .overflow_y_scroll()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .p(px(20.))
                    .shadow(theme.raised_shadow())
                    .child(card_body),
            )
    }

    fn render_input_dialog(
        &self,
        title: &str,
        description: Option<&str>,
        confirm_label: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut col = div().flex().flex_col().gap(px(12.)).w_full();

        col = col.child(dialog_title(title, theme));
        if let Some(desc) = description {
            col = col.child(dialog_description(desc, theme));
        }

        col = col.child(self.dialog_input.clone()).child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "dialog-cancel-btn",
                        "Cancel",
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .debug_selector(|| "dialog-cancel-btn".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                )
                .child(
                    button(
                        "dialog-confirm-btn",
                        confirm_label.to_owned(),
                        None,
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .debug_selector(|| "dialog-confirm-btn".into())
                    .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                ),
        );

        col
    }

    fn render_new_item_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();

        for (idx, &(ty, label)) in NEW_ITEM_TYPES.iter().enumerate() {
            let active = self.new_item_type == ty;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("new-item-type", idx))
                    .flex()
                    .h(px(crate::grow(theme.scale, 28.)))
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.new_item_type = ty.to_owned();
                        cx.notify();
                    }))
                    .child(icon(item_type_icon(ty), 13., fg))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("New Item", theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Item Type"),
                    )
                    .child(pills),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Title"),
                    )
                    .child(self.dialog_input.clone()),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-new-item-cancel",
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
                            "dialog-new-item-create",
                            "Create Item",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_tag_color_picker(
        &self,
        tag: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current_color = self
            .state
            .read(cx)
            .tag_colors
            .get(tag)
            .map(|c| c.color.to_ascii_lowercase());
        let has_current = current_color.is_some();
        let accent = theme.accent;

        let mut grid = div().flex().flex_wrap().gap(px(8.)).w_full();
        for (idx, &(name, hex)) in TAG_PALETTE.iter().enumerate() {
            let selected = current_color.as_deref() == Some(&hex.to_ascii_lowercase());
            let swatch_color = parse_hex_color(hex).unwrap_or(theme.primary);
            let tag_clone = tag.to_owned();

            grid = grid.child(
                div()
                    .id(("tag-swatch", idx))
                    .flex()
                    .w(px(crate::grow(theme.scale, 92.)))
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .py(px(8.))
                    .cursor_pointer()
                    .when(selected, |d| d.border_color(theme.primary).bg(theme.primary_soft))
                    .when(!selected, |d| {
                        d.border_color(Hsla::transparent_black())
                            .hover(move |s| s.bg(accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let t = tag_clone.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.set_tag_color_at_slot(&t, Some(hex), Some(idx + 1), cx);
                        });
                    }))
                    .child(div().size(px(22.)).rounded_full().bg(swatch_color))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .font_family(theme.font_mono.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{}", idx + 1)),
                            ),
                    ),
            );
        }

        let tag_for_remove = tag.to_owned();
        let mut footer = div()
            .mt(px(4.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.));

        if has_current {
            footer = footer.child(
                button(
                    "dialog-tag-color-remove",
                    "Remove colour",
                    None,
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let t = tag_for_remove.clone();
                    this.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        st.set_tag_color(&t, None, cx);
                    });
                })),
            );
        }

        footer = footer.child(
            button(
                "dialog-tag-color-cancel",
                "Cancel",
                None,
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(&format!("Colour for \"{tag}\""), theme))
            .child(grid)
            .child(footer)
    }

    fn activate_first_tabs_switcher_match(&mut self, cx: &mut Context<Self>) {
        let query = fold_for_search(self.tabs_switcher_input.read(cx).text().trim());
        let (open_entries, closed_entries) = {
            let st = self.state.read(cx);
            collect_tabs_switcher_entries(st, &query)
        };
        if let Some(first) = open_entries.into_iter().next() {
            self.state.update(cx, |st, cx| {
                activate_switcher_open_entry(st, first.target, cx);
                st.close_tabs_switcher(cx);
            });
        } else if let Some(first_closed) = closed_entries.into_iter().next() {
            self.state.update(cx, |st, cx| {
                reopen_closed_tab_at(st, first_closed.history_index, cx);
                st.close_tabs_switcher(cx);
            });
        }
    }

    fn render_tabs_switcher(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query = fold_for_search(self.tabs_switcher_input.read(cx).text().trim());
        let (open_entries, closed_entries) = {
            let st = self.state.read(cx);
            collect_tabs_switcher_entries(st, &query)
        };

        let hover_bg = theme.accent;
        let muted_fg = theme.muted_foreground;
        let popover_fg = theme.popover_foreground;

        let mut list = div()
            .id("tabs-switcher-list")
            .flex()
            .flex_col()
            .gap(px(2.))
            .max_h(px(340.))
            .overflow_y_scroll()
            .p(px(6.));

        let total = open_entries.len() + closed_entries.len();
        if total == 0 {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .py(px(28.))
                    .text_size(px(13. * theme.scale))
                    .text_color(muted_fg)
                    .child("No matching tabs"),
            );
        } else {
            if !open_entries.is_empty() {
                list = list.child(
                    div()
                        .px(px(8.))
                        .pt(px(4.))
                        .pb(px(2.))
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted_fg)
                        .child("Open Tabs"),
                );
                for (idx, entry) in open_entries.into_iter().enumerate() {
                    let target = entry.target.clone();
                    let row_bg = if entry.is_active {
                        with_alpha(theme.primary, 0.08)
                    } else {
                        gpui::Hsla::transparent_black()
                    };
                    let mut row = div()
                        .id(("tabs-switcher-open", idx))
                        .flex()
                        .flex_none()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(6.))
                        .px(px(8.))
                        .py(px(7.))
                        .bg(row_bg)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let target = target.clone();
                            this.state.update(cx, |st, cx| {
                                activate_switcher_open_entry(st, target, cx);
                                st.close_tabs_switcher(cx);
                            });
                        }))
                        .child(icon(
                            entry.icon,
                            14.,
                            if entry.is_active {
                                theme.primary
                            } else {
                                muted_fg
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(13. * theme.scale))
                                .font_weight(if entry.is_active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(popover_fg)
                                .child(entry.title),
                        );

                    if entry.is_pinned {
                        row = row.child(tabs_switcher_badge(
                            "Pinned",
                            theme.primary_soft,
                            theme.primary_deep,
                            theme,
                        ));
                    }
                    if entry.is_split {
                        row = row.child(tabs_switcher_badge(
                            "Split",
                            theme.secondary,
                            theme.secondary_foreground,
                            theme,
                        ));
                    }
                    row = row.child(tabs_switcher_badge(
                        entry.kind,
                        theme.muted,
                        muted_fg,
                        theme,
                    ));
                    list = list.child(row);
                }
            }

            if !closed_entries.is_empty() {
                list = list.child(
                    div()
                        .px(px(8.))
                        .pt(px(8.))
                        .pb(px(2.))
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted_fg)
                        .child("Recently Closed"),
                );
                for (idx, entry) in closed_entries.into_iter().enumerate() {
                    let hist_idx = entry.history_index;
                    let row = div()
                        .id(("tabs-switcher-closed", idx))
                        .flex()
                        .flex_none()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(6.))
                        .px(px(8.))
                        .py(px(7.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.state.update(cx, |st, cx| {
                                reopen_closed_tab_at(st, hist_idx, cx);
                                st.close_tabs_switcher(cx);
                            });
                        }))
                        .child(icon(entry.icon, 14., muted_fg))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(13. * theme.scale))
                                .text_color(muted_fg)
                                .child(entry.title),
                        )
                        .child(tabs_switcher_badge(
                            "Reopen",
                            theme.muted,
                            muted_fg,
                            theme,
                        ))
                        .child(tabs_switcher_badge(
                            entry.kind,
                            theme.muted,
                            muted_fg,
                            theme,
                        ));
                    list = list.child(row);
                }
            }
        }

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_start()
            .justify_center()
            .pt(px(68.))
            .px(px(16.))
            .pb(px(16.))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.state.update(cx, |st, cx| st.close_tabs_switcher(cx));
                }
            }))
            .child(
                div()
                    .id("tabs-switcher-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000044))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.update(cx, |st, cx| st.close_tabs_switcher(cx));
                        }),
                    ),
            )
            .child(
                div()
                    .id("tabs-switcher-modal")
                    .debug_selector(|| "tabs-switcher-modal".into())
                    .occlude()
                    .relative()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(crate::grow(theme.scale, 520.)))
                    .overflow_hidden()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow(theme.raised_shadow())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(12.))
                            .py(px(10.))
                            .border_b_1()
                            .border_color(theme.border)
                            .child(icon("search", 15., muted_fg))
                            .child(div().flex_1().min_w_0().child(self.tabs_switcher_input.clone()))
                            .child(
                                div()
                                    .id("tabs-switcher-close")
                                    .flex()
                                    .size(px(26.))
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.state.update(cx, |st, cx| st.close_tabs_switcher(cx));
                                    }))
                                    .child(icon("x", 14., muted_fg)),
                            ),
                    )
                    .child(list),
            )
    }

    fn render_group_attachment_confirm(
        &self,
        pending: &PendingExternalAttachment,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let message = format!(
            "\"{}\" is stored in the shared group library \"{}\". Opening it will run your system's default application for that file type.",
            pending.filename, pending.library_name
        );

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .px(px(12.))
            .py(px(12.))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.state
                        .update(cx, |st, cx| st.cancel_pending_external_attachment(cx));
                }
            }))
            .child(
                div()
                    .id("group-attachment-confirm-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000044))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state
                                .update(cx, |st, cx| st.cancel_pending_external_attachment(cx));
                        }),
                    ),
            )
            .child(
                div()
                    .id("group-attachment-confirm-modal")
                    .debug_selector(|| "group-attachment-confirm-modal".into())
                    .occlude()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .w_full()
                    .max_w(px(crate::grow(theme.scale, 440.)))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .p(px(20.))
                    .shadow(theme.raised_shadow())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex()
                                    .size(px(30.))
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(8.))
                                    .bg(theme.warning)
                                    .border_1()
                                    .border_color(with_alpha(theme.warning_foreground, 0.25))
                                    .child(icon("alert-triangle", 16., theme.warning_foreground)),
                            )
                            .child(dialog_title(
                                "Open file from shared group library?",
                                theme,
                            )),
                    )
                    .child(dialog_description(&message, theme))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.muted)
                            .px(px(10.))
                            .py(px(8.))
                            .child(icon("file-text", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.popover_foreground)
                                    .child(pending.filename.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(pending.library_name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(4.))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                button(
                                    "group-att-confirm-cancel",
                                    "Cancel",
                                    None,
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .debug_selector(|| "group-att-confirm-cancel".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.cancel_pending_external_attachment(cx);
                                    });
                                })),
                            )
                            .child(
                                button(
                                    "group-att-confirm-open",
                                    "Open File",
                                    None,
                                    ButtonVariant::Primary,
                                    30.,
                                    theme,
                                )
                                .debug_selector(|| "group-att-confirm-open".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.confirm_pending_external_attachment(cx);
                                    });
                                })),
                            ),
                    ),
            )
    }

    fn render_confirm_dialog(
        &self,
        title: &str,
        body: String,
        confirm_label: &str,
        theme: &ThemeTokens,
        on_confirm: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(title, theme))
            .child(dialog_description(&body, theme))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-confirm-cancel",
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
                            "dialog-confirm-danger",
                            confirm_label.to_owned(),
                            None,
                            ButtonVariant::Danger,
                            30.,
                            theme,
                        )
                        .on_click(on_confirm),
                    ),
            )
    }

    fn render_attachment_confirm_dialog(
        &self,
        selector: &'static str,
        title: &str,
        body: String,
        confirm_label: &str,
        theme: &ThemeTokens,
        on_confirm: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .debug_selector(move || selector.to_owned())
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(title, theme))
            .child(dialog_description(&body, theme))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-attachment-cancel",
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "dialog-attachment-cancel-btn".into())
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-attachment-confirm",
                            confirm_label.to_owned(),
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "dialog-attachment-confirm-btn".into())
                        .on_click(on_confirm),
                    ),
            )
    }

    fn render_customize_cards_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cards = self.state.read(cx).card_view_config();
        let toggle = |id, label, checked, field: fn(&mut AppState) -> &mut bool| {
            customize_toggle_row(
                id,
                label,
                checked,
                theme,
                cx.listener(move |this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        let value = field(st);
                        *value = !*value;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            )
        };
        let heading = |label: &'static str| {
            div()
                .text_size(px(13. * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.popover_foreground)
                .child(label)
        };
        let body = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(10.))
            .child(card_choice_row(
                heading("Card density"),
                cards.density,
                &[
                    (
                        "density-comfortable",
                        "Comfortable",
                        CardDensity::Comfortable,
                    ),
                    ("density-compact", "Compact", CardDensity::Compact),
                ],
                theme,
                &self.state,
                |st, density| st.card_density = density,
            ))
            .child(card_choice_row(
                heading("Right-side preview"),
                cards.tile,
                &[
                    ("card-tile-pdf-site", "PDF & Site", CardTileMode::PdfOrSite),
                    ("card-tile-pdf", "PDF only", CardTileMode::PdfOnly),
                    ("card-tile-off", "Off", CardTileMode::Off),
                ],
                theme,
                &self.state,
                |st, mode| st.card_tile_mode = mode,
            ))
            .child(toggle(
                "card-opt-fetch-site-icons",
                "Fetch website favicons",
                cards.fetch_site_icons,
                |st| &mut st.card_fetch_site_icons,
            ))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("Fetching icons sends requests to websites in your library."),
            )
            .child(divider(theme))
            .child(heading("Fields"))
            .child(toggle(
                "card-opt-star",
                "Show star toggle",
                cards.show_star,
                |st| &mut st.show_card_star,
            ))
            .child(toggle(
                "card-opt-tags",
                "Show tag badges",
                cards.show_tags,
                |st| &mut st.show_card_tags,
            ))
            .child(toggle(
                "card-opt-venue",
                "Show venue / publication",
                cards.show_venue,
                |st| &mut st.show_card_venue,
            ))
            .child(toggle(
                "card-opt-abstract",
                "Show abstract snippet",
                cards.show_abstract,
                |st| &mut st.show_card_abstract,
            ))
            .child(toggle("card-opt-doi", "Show DOI", cards.show_doi, |st| {
                &mut st.show_card_doi
            }))
            .child(toggle(
                "card-opt-citekey",
                "Show citation key",
                cards.show_citekey,
                |st| &mut st.show_card_citekey,
            ))
            .child(toggle(
                "card-opt-icons",
                "Show item type & attachment icons",
                cards.show_icons,
                |st| &mut st.show_card_icons,
            ))
            .child(toggle(
                "card-opt-unread",
                "Show unread dots",
                cards.show_unread,
                |st| &mut st.show_unread_dots,
            ))
            .child(toggle(
                "card-opt-checkboxes",
                "Show selection checkboxes",
                cards.show_checkbox,
                |st| &mut st.show_list_checkboxes,
            ))
            .child(divider(theme))
            .child(heading("Action buttons"))
            .child(toggle(
                "card-opt-actions",
                "Show action buttons",
                cards.show_actions,
                |st| &mut st.show_card_actions,
            ))
            .when(cards.show_actions, |d| {
                d.child(toggle(
                    "card-opt-action-primary",
                    "Open / Find PDF",
                    cards.actions.primary,
                    |st| &mut st.show_card_action_primary,
                ))
                .child(toggle(
                    "card-opt-action-webpage",
                    "Open webpage",
                    cards.actions.webpage,
                    |st| &mut st.show_card_action_webpage,
                ))
                .child(toggle(
                    "card-opt-action-cite",
                    "Cite",
                    cards.actions.cite,
                    |st| &mut st.show_card_action_cite,
                ))
                .child(toggle(
                    "card-opt-action-quick-copy",
                    "Quick Copy",
                    cards.actions.quick_copy,
                    |st| &mut st.show_card_action_quick_copy,
                ))
            });

        div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap(px(10.))
            .w_full()
            .child(dialog_title("Customise Cards", theme))
            .child(
                div()
                    .id("customize-cards-scroll")
                    .debug_selector(|| "customize-cards-scroll".into())
                    .min_h_0()
                    .max_h(px(540.))
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(divider(theme))
            .child(
                div()
                    .flex_none()
                    .mt(px(2.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-customize-reset",
                            "Reset Defaults",
                            None,
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "dialog-customize-reset".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |st, cx| {
                                st.reset_card_defaults(cx);
                            });
                        })),
                    )
                    .child(
                        button(
                            "dialog-customize-done",
                            "Done",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "dialog-customize-done".into())
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_add_by_identifier_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let draft = self.identifier_input.read(cx).text().trim().to_owned();
        let progress = self.state.read(cx).add_identifier_progress();
        let addable = AppState::has_addable_identifiers(&draft);
        let (status_badge_label, status_detail, is_detected): (String, String, bool) =
            if let Some((done, total)) = progress {
                (
                    "Adding items…".into(),
                    format!("Finished {done} of {total}. This window closes when everything is added."),
                    true,
                )
            } else if draft.is_empty() {
                (
                    "Ready".into(),
                    "Type or paste identifiers or web page addresses. Shift+Enter starts a new line.".into(),
                    false,
                )
            } else if addable {
                (
                    "Ready to add".into(),
                    "Press Enter to look up and add everything you entered.".into(),
                    true,
                )
            } else {
                (
                    "Nothing to add yet".into(),
                    "Enter a DOI, ISBN, PMID, PMCID, arXiv ID, or a web page address.".into(),
                    false,
                )
            };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Add Item by Identifier", theme))
            .child(dialog_description(
                "Supports DOI, ISBN, PMID, PMCID, arXiv ID, and web page addresses. Put one on each line, then press Enter.",
                theme,
            ))
            .child(self.identifier_input.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if is_detected {
                        theme.primary_line
                    } else {
                        theme.border_soft
                    })
                    .bg(if is_detected {
                        theme.primary_tint
                    } else {
                        theme.muted
                    })
                    .px(px(10.))
                    .py(px(7.))
                    .child(icon(
                        if is_detected {
                            "wand-sparkles"
                        } else {
                            "info"
                        },
                        13.,
                        if is_detected {
                            theme.primary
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
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_detected {
                                        theme.primary_deep
                                    } else {
                                        theme.foreground
                                    })
                                    .child(status_badge_label),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(status_detail),
                            ),
                    ),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-id-cancel",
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
                            "dialog-id-confirm",
                            if progress.is_some() { "Adding…" } else { "Add" },
                            Some("wand-sparkles"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_import_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div()
            .debug_selector(|| "import-format-pills".into())
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .w_full();

        for (idx, &(fmt_id, label)) in IMPORT_FORMATS.iter().enumerate() {
            let active = self.import_format == fmt_id;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("import-fmt", idx))
                    .debug_selector(move || format!("import-format-pill-{fmt_id}"))
                    .flex()
                    .h(px(crate::grow(theme.scale, 28.)))
                    .flex_none()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.import_format = fmt_id.to_owned();
                        let ph = import_placeholder_for_format(fmt_id);
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder(ph, cx);
                        });
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        let is_mendeley = self.import_format == "mendeley";

        div()
            .debug_selector(|| "import-file-dialog".into())
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Import References", theme))
            .child(dialog_description(
                "Import references from BibTeX, RIS, CSL-JSON, EndNote XML, Zotero RDF, PubMed, MODS, Zotero, or Mendeley Desktop.",
                theme,
            ))
            .child(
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
                            .child("Source file path"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .w_full()
                            .child(
                                div()
                                    .debug_selector(|| "import-path-input".into())
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.dialog_input.clone()),
                            )
                            .child(
                                button(
                                    "dialog-import-browse",
                                    "Browse…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .debug_selector(|| "import-browse-btn".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.browse_import_file(cx);
                                })),
                            ),
                    ),
            )
            .when(is_mendeley, |col| {
                col.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(theme.primary_line)
                        .bg(theme.primary_soft)
                        .px(px(10.))
                        .py(px(7.))
                        .child(icon("info", 13., theme.primary_deep))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.primary_deep)
                                        .child("Mendeley Desktop library location"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11. * theme.scale))
                                        .font_family(theme.font_mono.clone())
                                        .text_color(theme.secondary_foreground)
                                        .child(mendeley_location_hint()),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Format"),
                    )
                    .child(pills),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-import-cancel",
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
                            "dialog-import-submit",
                            "Import",
                            Some("upload"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "import-dialog-submit".into())
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    #[cfg(target_arch = "wasm32")]
    fn render_export_dialog(
        &self,
        scope: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();

        for (idx, &(fmt_id, label, ext)) in EXPORT_FORMATS.iter().enumerate() {
            let active = self.export_format == fmt_id;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("export-fmt", idx))
                    .flex()
                    .h(px(crate::grow(theme.scale, 28.)))
                    .flex_none()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_format = fmt_id.to_owned();
                        let cur = this.dialog_input.read(cx).text().trim().to_owned();
                        if cur.is_empty() || cur.starts_with("zinc-export.") {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_text(format!("zinc-export.{ext}"), cx);
                            });
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Export Library", theme))
            .child(dialog_description(
                &format!("Export {scope} to a standard bibliographic interchange format."),
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Format"),
                    )
                    .child(pills),
            )
            .child(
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
                            .child("Destination path"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .w_full()
                            .child(div().flex_1().min_w_0().child(self.dialog_input.clone()))
                            .child(
                                button(
                                    "dialog-export-browse",
                                    "Browse…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.browse_export_path(cx);
                                })),
                            ),
                    ),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-export-cancel",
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
                            "dialog-export-submit",
                            "Export",
                            Some("download"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_collection_style_picker_dialog(
        &self,
        key: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (col_name, style, sections, is_nested) = {
            let st = self.state.read(cx);
            let col = st.collections.iter().find(|c| c.key == key);
            (
                col.map(|c| c.name.clone())
                    .unwrap_or_else(|| "Collection".into()),
                st.collection_styles.style_of(key),
                st.collection_styles.sections.clone(),
                col.is_some_and(|c| c.parent_key.is_some()),
            )
        };

        let preview_icon = style.icon.as_deref().unwrap_or("folder-filled");
        let preview_tint = if let Some(hex) = style.color.as_deref().and_then(palette_hex) {
            let base =
                parse_hex_color(hex).unwrap_or_else(|| collection_folder_color(key, theme.dark));
            theme.adapt_accent(base)
        } else {
            collection_folder_color(key, theme.dark)
        };

        let hover_bg = with_alpha(theme.foreground, 0.05);
        let accent = theme.accent;
        let tabs: &[(&str, &str)] = if is_nested {
            &[("color", "Colour"), ("icon", "Icon")]
        } else {
            &[("color", "Colour"), ("icon", "Icon"), ("section", "Section")]
        };

        let mut tab_bar = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded(px(8.))
            .bg(theme.muted)
            .p(px(2.))
            .w_full();
        for (tidx, &(tid, tlabel)) in tabs.iter().enumerate() {
            let active = self.col_style_tab == tid;
            tab_bar = tab_bar.child(
                div()
                    .id(("col-style-tab", tidx))
                    .flex()
                    .flex_1()
                    .h(px(crate::grow(theme.scale, 26.)))
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.background).shadow(theme.sm_shadow()))
                    .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.col_style_tab = tid.to_owned();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(theme.foreground)
                            .child(tlabel),
                    ),
            );
        }

        let body = match self.col_style_tab.as_str() {
            "icon" => {
                let mut grid = div()
                    .id("col-icon-grid")
                    .occlude()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .max_h(px(240.))
                    .overflow_y_scroll();

                // Default folder option
                let default_sel = style.icon.is_none();
                let k_def = key.to_owned();
                grid = grid.child(
                    div()
                        .id("col-icon-default")
                        .flex()
                        .size(px(40.))
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .border_1()
                        .cursor_pointer()
                        .when(default_sel, |d| {
                            d.bg(theme.primary_tint).border_color(theme.primary)
                        })
                        .when(!default_sel, |d| {
                            d.border_color(theme.border_soft)
                                .bg(theme.background)
                                .hover(move |s| s.bg(accent))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = k_def.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_collection_icon(&k, None, cx);
                            });
                        }))
                        .child(icon("folder-filled", 18., preview_tint)),
                );

                for (idx, &ic_name) in COLLECTION_ICONS.iter().enumerate() {
                    let selected = style.icon.as_deref() == Some(ic_name);
                    let k_ic = key.to_owned();
                    grid = grid.child(
                        div()
                            .id(("col-icon-opt", idx))
                            .flex()
                            .size(px(40.))
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .border_1()
                            .cursor_pointer()
                            .when(selected, |d| {
                                d.bg(theme.primary_tint).border_color(theme.primary)
                            })
                            .when(!selected, |d| {
                                d.border_color(theme.border_soft)
                                    .bg(theme.background)
                                    .hover(move |s| s.bg(accent))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let k = k_ic.clone();
                                this.state.update(cx, |st, cx| {
                                    st.set_collection_icon(&k, Some(ic_name), cx);
                                });
                            }))
                            .child(icon(ic_name, 17., preview_tint)),
                    );
                }
                grid.into_any_element()
            }
            "section" if !is_nested => {
                let mut list = div().flex().flex_col().gap(px(5.)).w_full();
                let none_sel = style.section.is_none();
                let k_none = key.to_owned();
                list = list.child(
                    div()
                        .id("col-sec-none")
                        .flex()
                        .items_center()
                        .justify_between()
                        .rounded(px(7.))
                        .border_1()
                        .px(px(10.))
                        .py(px(7.))
                        .cursor_pointer()
                        .when(none_sel, |d| {
                            d.bg(theme.primary_tint).border_color(theme.primary_line)
                        })
                        .when(!none_sel, |d| {
                            d.bg(theme.background)
                                .border_color(theme.border_soft)
                                .hover(move |s| s.bg(hover_bg))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = k_none.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_collection_section(&k, None, cx);
                            });
                        }))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(theme.foreground)
                                .child("None (Default Collections)"),
                        )
                        .when(none_sel, |d| d.child(icon("check", 14., theme.primary))),
                );

                for (idx, sec) in sections.iter().enumerate() {
                    let selected = style.section.as_deref() == Some(sec.as_str());
                    let k_sec = key.to_owned();
                    let s_name = sec.clone();
                    list = list.child(
                        div()
                            .id(("col-sec-opt", idx))
                            .flex()
                            .items_center()
                            .justify_between()
                            .rounded(px(7.))
                            .border_1()
                            .px(px(10.))
                            .py(px(7.))
                            .cursor_pointer()
                            .when(selected, |d| {
                                d.bg(theme.primary_tint).border_color(theme.primary_line)
                            })
                            .when(!selected, |d| {
                                d.bg(theme.background)
                                    .border_color(theme.border_soft)
                                    .hover(move |s| s.bg(hover_bg))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let k = k_sec.clone();
                                let s = s_name.clone();
                                this.state.update(cx, |st, cx| {
                                    st.set_collection_section(&k, Some(&s), cx);
                                });
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(icon("folder-tree", 13., theme.muted_foreground))
                                    .child(
                                        div()
                                            .text_size(px(12.5 * theme.scale))
                                            .text_color(theme.foreground)
                                            .child(sec.clone()),
                                    ),
                            )
                            .when(selected, |d| d.child(icon("check", 14., theme.primary))),
                    );
                }

                let k_new_sec = key.to_owned();
                list = list.child(
                    div().mt(px(4.)).child(
                        button(
                            "col-sec-new-btn",
                            "New Section…",
                            Some("folder-plus"),
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = k_new_sec.clone();
                            this.state.update(cx, |st, cx| {
                                st.open_dialog = Some(ActiveDialog::NewCollectionSection {
                                    assign_collection_key: Some(k),
                                });
                                cx.notify();
                            });
                        })),
                    ),
                );
                list.into_any_element()
            }
            _ => {
                // Colour tab: 8 exact Quiet Paper palette colors + Default
                let mut grid = div().flex().flex_wrap().gap(px(8.)).w_full();
                for (idx, &(cid, cname, hex)) in COLLECTION_PALETTE.iter().enumerate() {
                    let selected = style.color.as_deref() == Some(cid);
                    let sw = parse_hex_color(hex).unwrap_or(theme.primary);
                    let k_col = key.to_owned();
                    grid = grid.child(
                        div()
                            .id(("col-pal-swatch", idx))
                            .flex()
                            .w(px(crate::grow(theme.scale, 98.)))
                            .flex_col()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(8.))
                            .border_1()
                            .py(px(8.))
                            .cursor_pointer()
                            .when(selected, |d| {
                                d.border_color(theme.primary).bg(theme.primary_soft)
                            })
                            .when(!selected, |d| {
                                d.border_color(theme.border_soft)
                                    .bg(theme.background)
                                    .hover(move |s| s.bg(accent))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let k = k_col.clone();
                                this.state.update(cx, |st, cx| {
                                    st.set_collection_color(&k, Some(cid), cx);
                                });
                            }))
                            .child(div().size(px(22.)).rounded_full().bg(sw))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(cname),
                            ),
                    );
                }

                // Default swatch
                let def_sel = style.color.is_none();
                let k_def = key.to_owned();
                let auto_tint = collection_folder_color(key, theme.dark);
                grid = grid.child(
                    div()
                        .id("col-pal-default")
                        .flex()
                        .w(px(crate::grow(theme.scale, 98.)))
                        .flex_col()
                        .items_center()
                        .gap(px(4.))
                        .rounded(px(8.))
                        .border_1()
                        .py(px(8.))
                        .cursor_pointer()
                        .when(def_sel, |d| {
                            d.border_color(theme.primary).bg(theme.primary_soft)
                        })
                        .when(!def_sel, |d| {
                            d.border_color(theme.border_soft)
                                .bg(theme.background)
                                .hover(move |s| s.bg(accent))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = k_def.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_collection_color(&k, None, cx);
                            });
                        }))
                        .child(
                            div()
                                .flex()
                                .size(px(22.))
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .border_1()
                                .border_color(theme.border)
                                .child(icon("folder-filled", 13., auto_tint)),
                        )
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.secondary_foreground)
                                .child("Default"),
                        ),
                );
                grid.into_any_element()
            }
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Collection Appearance", theme))
            // Live preview chip
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.canvas)
                    .px(px(12.))
                    .py(px(8.))
                    .child(icon(preview_icon, 16., preview_tint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(col_name),
                    ),
            )
            .child(tab_bar)
            .child(body)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .child(
                        button(
                            "dialog-col-style-done",
                            "Done",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_merge_tag_dialog(
        &self,
        tag: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let candidates: Vec<String> = {
            let st = self.state.read(cx);
            let q = self.dialog_input.read(cx).text().trim().to_ascii_lowercase();
            st.tags
                .iter()
                .map(|t| t.tag.clone())
                .filter(|t| t != tag && (q.is_empty() || t.to_ascii_lowercase().contains(&q)))
                .take(16)
                .collect()
        };

        let hover_border = with_alpha(theme.primary, 0.5);
        let mut chips = div().flex().flex_wrap().gap(px(5.)).w_full();
        for (idx, cand) in candidates.iter().enumerate() {
            let target_val = cand.clone();
            chips = chips.child(
                div()
                    .id(("merge-tag-cand", idx))
                    .flex()
                    .h(px(crate::grow(theme.scale, 24.)))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .px(px(9.))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let v = target_val.clone();
                        this.dialog_input.update(cx, |inp, cx| inp.set_text(v, cx));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .child(cand.clone()),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(&format!("Merge tag \"{tag}\""), theme))
            .child(dialog_description(
                "All items with this tag will receive the target tag, and the original tag will be removed.",
                theme,
            ))
            .child(dialog_field_label("Target tag", theme, self.dialog_input.clone()))
            .when(!candidates.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child("Existing tags"),
                        )
                        .child(chips),
                )
            })
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-merge-tag-cancel",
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
                            "dialog-merge-tag-confirm",
                            "Merge Tags",
                            Some("git-merge"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_shortcut_help_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Shortcuts that can be changed in Settings show the keys now in force.
        let shortcuts = self.state.read(cx).shortcuts.clone();
        let changeable = |rows: &[(&str, &str)]| -> Vec<(String, String)> {
            rows.iter()
                .map(|(id, desc)| (shortcuts.display(id), (*desc).to_owned()))
                .collect()
        };
        let mut view_rows = changeable(&[
            ("library.copy_citation", "Copy citation"),
            ("library.copy_bibliography", "Copy bibliography"),
            ("app.settings", "Open Settings"),
            ("app.toggle_sidebar", "Toggle left sidebar"),
            ("app.toggle_item_pane", "Toggle item pane"),
            ("nav.next_pane", "Move to the next pane"),
            ("nav.previous_pane", "Move to the previous pane"),
            ("tabs.next", "Next tab"),
            ("tabs.previous", "Previous tab"),
            ("tabs.close", "Close the current tab"),
        ]);
        let main_key = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
        view_rows.push((
            format!("{main_key}+1 – 9"),
            "Go to tab 1–9 (9 is the last)".to_owned(),
        ));
        view_rows.push(("Esc".to_owned(), "Close menus & dialogs".to_owned()));
        // In the library the document-search keys also go to the quick search box.
        let mut library_rows = vec![(
            format!(
                "{} / {}",
                shortcuts.display("reader.find"),
                shortcuts.display("library.focus_search")
            ),
            "Focus quick search".to_owned(),
        )];
        library_rows.extend(changeable(&[
            ("library.advanced_search", "Advanced / Saved search"),
            ("library.new_item", "New item"),
            ("library.add_by_identifier", "Add by identifier (DOI/ISBN)"),
        ]));
        library_rows.push(("1 – 9".to_owned(), "Toggle coloured tag slots 1–9".to_owned()));
        library_rows.push(("Delete".to_owned(), "Move selected items to Trash".to_owned()));
        let groups: Vec<(&str, Vec<(String, String)>)> = vec![
            ("Library & Search", library_rows),
            ("Citations & View", view_rows),
        ];

        let mut cols = div().flex().gap(px(16.)).w_full();
        for (group_title, rows) in &groups {
            let mut col = div().flex().flex_col().flex_1().min_w_0().gap(px(6.)).child(
                div()
                    .text_size(px(11. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(group_title.to_uppercase()),
            );
            for (keys, desc) in rows {
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .rounded(px(6.))
                        .bg(theme.muted)
                        .px(px(8.))
                        .py(px(5.))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(desc.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .rounded(px(4.))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .px(px(6.))
                                .py(px(1.))
                                .text_size(px(10.5 * theme.scale))
                                .font_family(theme.font_mono.clone())
                                .text_color(theme.secondary_foreground)
                                .child(keys.clone()),
                        ),
                );
            }
            cols = cols.child(col);
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Keyboard Shortcuts", theme))
            .child(cols)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .child(
                        button(
                            "dialog-shortcuts-done",
                            "Close",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_diagnostic_report_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let rows: Vec<(&'static str, String)> = {
            let st = self.state.read(cx);
            let sync_summary = match &st.sync_status {
                SyncState::Idle => "Ready".into(),
                SyncState::Syncing => "Syncing…".into(),
                SyncState::Synced(msg) if !msg.trim().is_empty() => msg.clone(),
                SyncState::Synced(_) => "Up to date".into(),
                SyncState::Error(_) => "Sync error".into(),
            };
            vec![
                (
                    "Library file",
                    if st.is_demo {
                        "Sample library".into()
                    } else {
                        st.db_path.clone()
                    },
                ),
                (
                    "Library mode",
                    if st.is_demo {
                        "Demo library".into()
                    } else {
                        "Local library".into()
                    },
                ),
                ("Items", st.total_items.to_string()),
                ("Collections", st.collections.len().to_string()),
                ("Saved searches", st.saved_searches.len().to_string()),
                (
                    "Tags",
                    if st.tags_loaded {
                        st.tags.len().to_string()
                    } else {
                        "Loaded on demand".into()
                    },
                ),
                ("Sync", sync_summary),
                (
                    "Integrations",
                    if st.service_status.connector_running || st.service_status.mcp_enabled {
                        "Connected".into()
                    } else {
                        "Offline".into()
                    },
                ),
                ("Citation formatting", st.cite_engine.label().to_owned()),
                ("Plugins", format!("{} installed", st.plugins.plugins.len())),
            ]
        };

        let log_path = zn_ui_theme::telemetry::log_file_path();
        let log_dir_path = zn_ui_theme::telemetry::log_dir();
        let recent_logs = zn_ui_theme::telemetry::read_recent_logs(25);
        let last_crash = zn_ui_theme::telemetry::read_last_crash();

        let mut rows = rows;
        rows.push(("Log file", log_path.to_string_lossy().into_owned()));
        if last_crash.is_some() {
            rows.push(("Previous crash log", "Saved (included in copied report)".into()));
        }

        let mut plain_report = rows
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(ref crash) = last_crash {
            plain_report.push_str("\n\n--- Last Crash Log ---\n");
            plain_report.push_str(crash);
        }
        if !recent_logs.is_empty() {
            plain_report.push_str("\n\n--- Recent Activity Log ---\n");
            plain_report.push_str(&recent_logs);
        }

        let mut table = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .p(px(10.));

        for (k, v) in &rows {
            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(*k),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12. * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.foreground)
                            .child(v.clone()),
                    ),
            );
        }

        let log_preview_text = if recent_logs.is_empty() {
            "No recent log entries recorded yet.".to_owned()
        } else {
            recent_logs
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Diagnostic Report", theme))
            .child(dialog_description(
                "Summary of your library, connection status, and recent local activity log.",
                theme,
            ))
            .child(table)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Recent log entries (saved locally only)"),
                    )
                    .child(
                        div()
                            .max_h(px(130.))
                            .overflow_hidden()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.canvas)
                            .p(px(8.))
                            .text_size(px(10.5 * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.muted_foreground)
                            .child(log_preview_text),
                    ),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-diag-open-logs",
                            "Open Logs Folder",
                            Some("folder-open"),
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            #[cfg(not(target_arch = "wasm32"))]
                            let target = if log_path.is_file() {
                                log_path.clone()
                            } else {
                                let _ = std::fs::create_dir_all(&log_dir_path);
                                log_dir_path.clone()
                            };
                            #[cfg(target_arch = "wasm32")]
                            let target = {
                                let _ = &log_path;
                                log_dir_path.clone()
                            };
                            if let Err(err) = zn_ui_theme::platform::reveal_in_file_manager(&target) {
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        "Could not open logs folder",
                                        Some(err),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                            }
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "dialog-diag-copy",
                                    "Copy Report",
                                    Some("copy"),
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        plain_report.clone(),
                                    ));
                                    this.state.update(cx, |st, cx| {
                                        st.toast(
                                            "Copied diagnostic report",
                                            None,
                                            ToastKind::Success,
                                            cx,
                                        );
                                    });
                                })),
                            )
                            .child(
                                button(
                                    "dialog-diag-close",
                                    "Close",
                                    None,
                                    ButtonVariant::Primary,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                            ),
                    ),
            )
    }

    fn render_first_run_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        crate::first_run::render_first_run_page(self, theme, cx)
    }

    fn render_sync_status_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (sync_state, username, webdav, sync_conflicts, active_policy, progress, finished_at) = {
            let st = self.state.read(cx);
            (
                st.sync_status.clone(),
                st.service_status.zotero_username.clone(),
                st.service_status.webdav_url.clone(),
                st.sync_conflicts.clone(),
                st.zotero_sync_account().settings.conflicts,
                st.web_sync.progress().map(|p| p.label.clone()),
                last_synced_at(st),
            )
        };

        let (state_icon, state_color, badge_bg, badge_label, state_text) =
            match &sync_state {
                SyncState::Idle => (
                    "cloud",
                    theme.muted_foreground,
                    theme.muted,
                    "Idle",
                    "Ready to sync with Zotero cloud".to_owned(),
                ),
                SyncState::Syncing => (
                    "refresh-cw",
                    theme.primary_deep,
                    theme.primary_soft,
                    "Syncing",
                    progress.unwrap_or_else(|| "Synchronizing library changes…".to_owned()),
                ),
                SyncState::Synced(msg) => (
                    "circle-check",
                    theme.success_foreground,
                    theme.success,
                    "Synced",
                    if msg.is_empty() {
                        "Library is up to date".to_owned()
                    } else {
                        msg.clone()
                    },
                ),
                SyncState::Error(err) => (
                    "circle-alert",
                    theme.destructive,
                    theme.error,
                    "Error",
                    format!("Sync error: {err}"),
                ),
            };
        let conflict_count = sync_conflicts.len();
        let has_conflict = conflict_count > 0;

        let last_sync_display = last_synced_label(
            matches!(sync_state, SyncState::Syncing),
            finished_at.as_deref(),
            notifications_now_ms(),
        );

        let active_policy_desc = SYNC_CONFLICT_POLICIES
            .iter()
            .find(|(id, _, _)| *id == active_policy)
            .map(|(_, _, d)| *d)
            .unwrap_or("Choose how Zinc resolves conflicting local and remote edits.");

        let hover_border = with_alpha(theme.primary, 0.5);
        let mut policy_pills = div().flex().flex_wrap().gap(px(6.)).w_full();
        for (idx, &(pol_id, pol_label, _)) in SYNC_CONFLICT_POLICIES.iter().enumerate() {
            let selected = active_policy == pol_id;
            let fg = if selected {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };
            policy_pills = policy_pills.child(
                div()
                    .id(("sync-conflict-policy", idx))
                    .debug_selector(move || format!("sync-conflict-policy-{}", pol_id.as_str()))
                    .flex()
                    .h(px(crate::grow(theme.scale, 27.)))
                    .flex_none()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!selected, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.set_zotero_sync_conflicts(pol_id, cx);
                            st.toast(
                                format!("Conflict policy: {pol_label}"),
                                None,
                                ToastKind::Info,
                                cx,
                            );
                        });
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(pol_label),
                    ),
            );
        }

        let conflict_body = if !sync_conflicts.is_empty() {
            let mut list = div()
                .id("sync-conflicts-scroll")
                .occlude()
                .flex()
                .flex_col()
                .gap(px(8.))
                .max_h(px(210.))
                .overflow_y_scroll();

            for (idx, conflict) in sync_conflicts.iter().enumerate() {
                let cid_local = conflict.id.clone();
                let cid_remote = conflict.id.clone();
                let cid_both = conflict.id.clone();
                let meta_line = if !conflict.local_modified.is_empty()
                    || !conflict.remote_modified.is_empty()
                {
                    format!(
                        "Key {} · local {} vs remote {}",
                        conflict.item_key,
                        if conflict.local_modified.is_empty() {
                            "—"
                        } else {
                            &conflict.local_modified
                        },
                        if conflict.remote_modified.is_empty() {
                            "—"
                        } else {
                            &conflict.remote_modified
                        }
                    )
                } else {
                    format!("Item key {}", conflict.item_key)
                };

                list = list.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(with_alpha(theme.destructive, 0.4))
                        .bg(theme.error)
                        .p(px(10.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(icon("circle-alert", 14., theme.destructive))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.destructive)
                                        .child(conflict.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_family(theme.font_mono.clone())
                                .text_color(theme.secondary_foreground)
                                .child(meta_line),
                        )
                        .when(!conflict.diff_summary.is_empty(), |card| {
                            card.child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(conflict.diff_summary.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(
                                    button(
                                        ("dialog-sync-resolve-local", idx),
                                        "Keep Local",
                                        None,
                                        ButtonVariant::Outline,
                                        26.,
                                        theme,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = cid_local.clone();
                                        this.state.update(cx, |st, cx| {
                                            st.resolve_sync_conflict(
                                                &id,
                                                ConflictResolution::KeepLocal,
                                                cx,
                                            );
                                        });
                                    })),
                                )
                                .child(
                                    button(
                                        ("dialog-sync-resolve-remote", idx),
                                        "Keep Remote",
                                        None,
                                        ButtonVariant::Outline,
                                        26.,
                                        theme,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = cid_remote.clone();
                                        this.state.update(cx, |st, cx| {
                                            st.resolve_sync_conflict(
                                                &id,
                                                ConflictResolution::KeepRemote,
                                                cx,
                                            );
                                        });
                                    })),
                                )
                                .child(
                                    button(
                                        ("dialog-sync-resolve-both", idx),
                                        "Keep Both",
                                        None,
                                        ButtonVariant::Outline,
                                        26.,
                                        theme,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = cid_both.clone();
                                        this.state.update(cx, |st, cx| {
                                            st.resolve_sync_conflict(
                                                &id,
                                                ConflictResolution::KeepBoth,
                                                cx,
                                            );
                                        });
                                    })),
                                ),
                        ),
                );
            }
            list.into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(7.))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(10.))
                .py(px(8.))
                .child(icon("circle-check", 14., theme.success_foreground))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("No active conflicts. Selected policy applies automatically on next sync."),
                )
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(dialog_title("Sync Status & Conflicts", theme))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(5.))
                            .rounded_full()
                            .bg(badge_bg)
                            .px(px(9.))
                            .py(px(2.))
                            .child(icon(state_icon, 12., state_color))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(state_color)
                                    .child(badge_label),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(state_icon, 15., state_color))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(state_text),
                            ),
                    )
                    .child(divider(theme))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Last synced"),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(last_sync_display),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Zotero account"),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(username.unwrap_or_else(|| "Not connected".into())),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("WebDAV storage"),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(webdav.unwrap_or_else(|| "Not configured".into())),
                            ),
                    ),
            )
            // Conflict Resolution policy & status
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child("CONFLICT RESOLUTION"),
                            )
                            .child(
                                div()
                                    .rounded_full()
                                    .bg(if has_conflict {
                                        theme.error
                                    } else {
                                        theme.muted
                                    })
                                    .px(px(7.))
                                    .py(px(1.))
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if has_conflict {
                                        theme.destructive
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(if conflict_count == 1 {
                                        "1 conflict".to_owned()
                                    } else {
                                        format!("{conflict_count} conflicts")
                                    }),
                            ),
                    )
                    .child(policy_pills)
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(active_policy_desc),
                    )
                    .child(conflict_body),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-sync-account",
                            "Account Settings…",
                            Some("key-round"),
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |st, cx| {
                                st.open_dialog = Some(ActiveDialog::ZoteroSignIn);
                                cx.notify();
                            });
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "dialog-sync-close",
                                    "Close",
                                    None,
                                    ButtonVariant::Ghost,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                            )
                            .child(
                                button(
                                    "dialog-sync-now",
                                    "Sync Now",
                                    Some("refresh-cw"),
                                    ButtonVariant::Primary,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |st, cx| {
                                        st.run_menu_action(MenuAction::SyncNow, cx);
                                    });
                                })),
                            ),
                    ),
            )
    }

    fn render_duplicate_merge_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let groups = self.state.read(cx).duplicate_groups.clone();

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Merge Duplicate Items", theme))
            .child(dialog_description(
                "Pick a duplicate set, then choose which version to keep and which value each \
                 differing field keeps. Merge, or mark the set “Not Duplicates”.",
                theme,
            ));

        if groups.is_empty() {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .py(px(24.))
                    .px(px(16.))
                    .child(icon("circle-check", 22., theme.success_foreground))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("No duplicate sets detected"),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Your library has no pending duplicate items to merge."),
                    ),
            );
            return col.child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .child(
                        button(
                            "dialog-dup-close-empty",
                            "Close",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            );
        }

        let active_idx = self.selected_dup_group.min(groups.len() - 1);

        let hover_bg = with_alpha(theme.foreground, 0.04);
        let mut group_list = div()
            .id("dup-groups-scroll")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(4.))
            .max_h(px(148.))
            .overflow_y_scroll();

        for (idx, grp) in groups.iter().enumerate() {
            let selected = idx == active_idx;
            let group_keys = grp.keys.clone();
            group_list = group_list.child(
                div()
                    .id(("dup-group-row", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .py(px(7.))
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!selected, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border_soft)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_dup_group = idx;
                        let keys = group_keys.clone();
                        this.selected_dup_master = keys.first().cloned();
                        this.state
                            .update(cx, |st, cx| st.open_merge_items(keys, cx));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(theme.foreground)
                            .child(grp.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .rounded_full()
                                    .bg(theme.muted)
                                    .px(px(7.))
                                    .py(px(2.))
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(grp.reason.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{} items", grp.keys.len())),
                            ),
                    ),
            );
        }

        col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(format!("DETECTED SETS ({})", groups.len())),
                )
                .child(group_list),
        )
        .child(divider(theme))
        .child(self.duplicates_merge_pane(cx))
    }

    /// The merge pane lives in its own view so its choices, rows and footer stay in one
    /// place; it is created once and follows the set loaded in `AppState`.
    fn duplicates_merge_pane(&self, cx: &mut Context<Self>) -> Entity<DuplicatesMergePane> {
        if let Some(pane) = self.duplicates_pane.borrow().clone() {
            return pane;
        }
        let state = self.state.clone();
        let pane = cx.new(|cx| DuplicatesMergePane::new(state, cx));
        *self.duplicates_pane.borrow_mut() = Some(pane.clone());
        pane
    }

    fn render_plugin_manager_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let plugins = self.state.read(cx).plugins.plugins.clone();

        let mut list = div()
            .id("plugin-manager-scroll")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_h(px(340.))
            .overflow_y_scroll();

        let split_picker = !cx.can_select_mixed_files_and_dirs() || self.force_split_plugin_picker;

        if plugins.is_empty() {
            let empty_actions = if split_picker {
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-plugins-empty-install-file",
                            "Choose .znplugin / .zip…",
                            Some("plus"),
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.browse_install_plugin(true, false, cx);
                        })),
                    )
                    .child(
                        button(
                            "dialog-plugins-empty-install-folder",
                            "Choose Folder…",
                            Some("folder-open"),
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.browse_install_plugin(false, true, cx);
                        })),
                    )
                    .into_any_element()
            } else {
                button(
                    "dialog-plugins-empty-install",
                    "Install Plugin…",
                    Some("plus"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.browse_install_plugin(true, true, cx);
                }))
                .into_any_element()
            };
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .py(px(24.))
                    .px(px(16.))
                    .child(icon("puzzle", 22., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("No plugins installed"),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Install a plugin package (.znplugin, .zip) or folder to extend Zinc."),
                    )
                    .child(empty_actions),
            );
        } else {
            for (idx, plugin) in plugins.iter().enumerate() {
                let plugin_id = plugin.id.clone();
                let pid_for_confirm = plugin.id.clone();
                let pid_for_uninstall = plugin.id.clone();
                let confirming =
                    self.confirm_uninstall_plugin.as_deref() == Some(plugin.id.as_str());
                let header_left = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(plugin.name.clone()),
                    )
                    .child(
                        div()
                            .rounded_full()
                            .bg(theme.muted)
                            .px(px(6.))
                            .py(px(1.))
                            .text_size(px(10.5 * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.muted_foreground)
                            .child(format!("v{}", plugin.version)),
                    )
                    .child(
                        div()
                            .rounded_full()
                            .bg(theme.primary_tint)
                            .border_1()
                            .border_color(theme.primary_line)
                            .px(px(6.))
                            .py(px(1.))
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child("Installed"),
                    );

                let mut perms = div().flex().flex_wrap().gap(px(4.)).w_full();
                for perm in &plugin.permissions {
                    perms = perms.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.muted)
                            .px(px(7.))
                            .py(px(1.))
                            .child(icon("shield", 10., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(perm.clone()),
                            ),
                    );
                }

                let mut actions_row = div().flex().items_center().gap(px(6.));
                if confirming {
                    actions_row = actions_row
                        .child(
                            button(
                                ("dialog-plugin-confirm-uninstall", idx),
                                "Confirm Uninstall",
                                None,
                                ButtonVariant::Danger,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let pid = pid_for_uninstall.clone();
                                this.confirm_uninstall_plugin = None;
                                this.state.update(cx, |st, cx| {
                                    let _ = st.uninstall_plugin(&pid, cx);
                                });
                                cx.notify();
                            })),
                        )
                        .child(
                            button(
                                ("dialog-plugin-cancel-uninstall", idx),
                                "Cancel",
                                None,
                                ButtonVariant::Outline,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_uninstall_plugin = None;
                                cx.notify();
                            })),
                        );
                } else {
                    #[cfg(not(target_arch = "wasm32"))]
                    if !plugin.pending_approval.is_empty() {
                        let review_id = plugin.id.clone();
                        actions_row = actions_row.child(
                            button(
                                ("dialog-plugin-review-permissions", idx),
                                "Review permissions",
                                Some("shield"),
                                ButtonVariant::Outline,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let plan = this.state.read(cx).plugin_approval_plan(&review_id);
                                match plan {
                                    Ok(Some(plan)) => {
                                        this.plugin_install =
                                            Some(PluginInstallPrompt::review(plan));
                                    }
                                    Ok(None) => {}
                                    Err(err) => {
                                        this.state.update(cx, |st, cx| {
                                            st.toast(
                                                "Could not review plugin permissions",
                                                Some(err),
                                                ToastKind::Error,
                                                cx,
                                            );
                                        });
                                    }
                                }
                                cx.notify();
                            })),
                        );
                    }
                    actions_row = actions_row
                        .child(
                            button(
                                ("dialog-plugin-uninstall", idx),
                                "Uninstall",
                                None,
                                ButtonVariant::Ghost,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_uninstall_plugin = Some(pid_for_confirm.clone());
                                cx.notify();
                            })),
                        )
                        .child(
                            toggle_switch(("dialog-plugin-toggle", idx), plugin.enabled, theme)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let pid = plugin_id.clone();
                                    this.state.update(cx, |st, cx| {
                                        st.toggle_plugin_enabled(&pid, cx);
                                    });
                                })),
                        );
                }

                let mut card = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(header_left)
                            .child(actions_row),
                    );

                if !plugin.description.is_empty() {
                    card = card.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(plugin.description.clone()),
                    );
                }
                if !plugin.permissions.is_empty() {
                    card = card.child(perms);
                }

                list = list.child(card);
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(dialog_title("Plugins", theme))
                    .child(
                        div()
                            .rounded_full()
                            .bg(theme.success)
                            .px(px(8.))
                            .py(px(2.))
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.success_foreground)
                            .child("Sandboxed"),
                    ),
            )
            .child(dialog_description(
                "Plugins run in an isolated sandbox and only access the permissions listed below.",
                theme,
            ))
            .child(list)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(if split_picker {
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "dialog-plugins-install-file",
                                    "Choose .znplugin / .zip…",
                                    Some("plus"),
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .debug_selector(|| "install-plugin-browse-file".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.browse_install_plugin(true, false, cx);
                                })),
                            )
                            .child(
                                button(
                                    "dialog-plugins-install-folder",
                                    "Choose Folder…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .debug_selector(|| "install-plugin-browse-folder".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.browse_install_plugin(false, true, cx);
                                })),
                            )
                            .into_any_element()
                    } else {
                        button(
                            "dialog-plugins-install",
                            "Install Plugin…",
                            Some("plus"),
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "install-plugin-browse-mixed".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.browse_install_plugin(true, true, cx);
                        }))
                        .into_any_element()
                    })
                    .child(
                        button(
                            "dialog-plugins-done",
                            "Done",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_plugin_dialog(
        &self,
        plugin_id: &str,
        title: &str,
        subtitle: Option<&str>,
        tree_json: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let plugin_display = self
            .state
            .read(cx)
            .plugins
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .map(|p| p.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| plugin_id.to_owned());

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .flex_1()
                            .child(icon("puzzle", 16., theme.primary_deep))
                            .child(dialog_title(title, theme)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .rounded_full()
                            .bg(theme.primary_soft)
                            .border_1()
                            .border_color(theme.primary_line)
                            .px(px(8.))
                            .py(px(2.))
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child(plugin_display),
                    ),
            );

        if let Some(sub) = subtitle.map(str::trim).filter(|s| !s.is_empty()) {
            col = col.child(dialog_description(sub, theme));
        }

        let trimmed = tree_json.trim();
        let body_el: AnyElement = if let Some(parsed) = parse_mini_json(trimmed) {
            let root_node = parsed.get("root").unwrap_or(&parsed);
            let mut id_counter = 0usize;
            self.render_plugin_dialog_node(root_node, plugin_id, &mut id_counter, theme, cx)
        } else if trimmed.is_empty() {
            div()
                .text_size(px(12.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child("No content to display.")
                .into_any_element()
        } else {
            let mut lines = div().flex().flex_col().gap(px(4.)).w_full();
            for line in trimmed.lines() {
                let l = line.trim();
                if l.is_empty() {
                    continue;
                }
                lines = lines.child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .line_height(px(18. * theme.scale))
                        .text_color(theme.foreground)
                        .child(l.to_owned()),
                );
            }
            lines.into_any_element()
        };

        col.child(
            div()
                .id("plugin-dialog-body-scroll")
                .occlude()
                .flex()
                .flex_col()
                .w_full()
                .max_h(px(380.))
                .overflow_y_scroll()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .p(px(12.))
                .child(body_el),
        )
        .child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .justify_end()
                .child(
                    button(
                        "dialog-plugin-close",
                        "Close",
                        None,
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                ),
        )
    }

    fn render_plugin_dialog_node(
        &self,
        val: &MiniJson,
        plugin_id: &str,
        id_counter: &mut usize,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let nid = *id_counter;
        *id_counter += 1;

        if val.get("hidden").and_then(MiniJson::as_bool) == Some(true) {
            return div().into_any_element();
        }

        let ty = val
            .get("type")
            .and_then(MiniJson::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();

        match ty.as_str() {
            "stack" | "box" | "row" | "column" | "vstack" | "hstack" | "card" | "group"
            | "toolbar" | "form" | "scroll" | "grid" | "split" | "deck" => {
                let raw_dir = mj_prop(val, "direction")
                    .or_else(|| mj_prop(val, "orientation"))
                    .and_then(MiniJson::as_str)
                    .or_else(|| {
                        val.get("style")
                            .and_then(|s| s.get("direction"))
                            .and_then(MiniJson::as_str)
                    });
                let is_row = match raw_dir.map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("row" | "horizontal" | "row-reverse") => true,
                    Some("column" | "col" | "vertical" | "column-reverse") => false,
                    _ => matches!(ty.as_str(), "row" | "hstack" | "toolbar"),
                };
                let gap = mj_prop(val, "gap")
                    .or_else(|| val.get("style").and_then(|s| s.get("gap")))
                    .and_then(mj_space_px)
                    .unwrap_or(8.0);
                let wrap = mj_prop(val, "wrap")
                    .and_then(MiniJson::as_bool)
                    .unwrap_or(is_row);

                let mut el = div().flex().gap(px(gap));
                el = if is_row {
                    el.flex_row().items_center().when(wrap, |d| d.flex_wrap())
                } else {
                    el.flex_col().w_full()
                };
                if let Some(caption) = mj_prop(val, "caption").and_then(mj_text) {
                    if !caption.trim().is_empty() {
                        el = el.child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(caption),
                        );
                    }
                }
                if let Some(children) = mj_prop(val, "children").and_then(MiniJson::as_array) {
                    for child in children {
                        el = el.child(self.render_plugin_dialog_node(
                            child, plugin_id, id_counter, theme, cx,
                        ));
                    }
                }
                el.into_any_element()
            }
            "text" | "rich-text" => {
                let content = mj_prop(val, "text")
                    .or_else(|| mj_prop(val, "content"))
                    .or_else(|| mj_prop(val, "source"))
                    .or_else(|| mj_prop(val, "value"))
                    .and_then(mj_text)
                    .unwrap_or_default();
                let kind = mj_prop(val, "kind")
                    .or_else(|| mj_prop(val, "variant"))
                    .and_then(MiniJson::as_str)
                    .map(|s| s.to_ascii_lowercase());
                let (size, default_fg, default_weight, mono) = match kind.as_deref() {
                    Some("heading" | "heading1" | "heading2" | "heading3" | "title") => {
                        (13.5, theme.foreground, FontWeight::SEMIBOLD, false)
                    }
                    Some("label") => (11.5, theme.muted_foreground, FontWeight::MEDIUM, false),
                    Some("caption" | "muted" | "secondary") => {
                        (12.0, theme.muted_foreground, FontWeight::NORMAL, false)
                    }
                    Some("mono" | "code") => (11.5, theme.foreground, FontWeight::NORMAL, true),
                    _ => (12.5, theme.foreground, FontWeight::NORMAL, false),
                };
                let bold = mj_prop(val, "bold").and_then(MiniJson::as_bool).unwrap_or(false);
                let fg = mj_resolve_color(
                    mj_prop(val, "color").and_then(mj_color_str).as_deref(),
                    theme,
                    default_fg,
                );
                let mut el = div()
                    .text_size(px(size * theme.scale))
                    .line_height(px((size + 5.0) * theme.scale))
                    .font_weight(if bold {
                        FontWeight::SEMIBOLD
                    } else {
                        default_weight
                    })
                    .text_color(fg);
                if mono {
                    el = el.font_family(theme.font_mono.clone());
                }
                el.child(content).into_any_element()
            }
            "badge" => {
                let label = mj_prop(val, "label")
                    .or_else(|| mj_prop(val, "text"))
                    .and_then(mj_text)
                    .unwrap_or_default();
                let (bg, border, fg) = mj_tone_colors(
                    mj_prop(val, "tone")
                        .or_else(|| mj_prop(val, "variant"))
                        .and_then(MiniJson::as_str),
                    theme,
                );
                let ic = mj_prop(val, "icon").and_then(mj_icon_name);
                let mut badge = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .rounded_full()
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .px(px(8.))
                    .py(px(2.));
                if let Some(name) = ic.as_deref() {
                    badge = badge.child(icon(name, 11., fg));
                }
                badge
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .into_any_element()
            }
            "kv" | "key-value" | "keyvalue" | "stat" => {
                let key = mj_prop(val, "key")
                    .or_else(|| mj_prop(val, "label"))
                    .and_then(mj_text)
                    .unwrap_or_default();
                let value = mj_prop(val, "value")
                    .or_else(|| mj_prop(val, "text"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| "—".into());
                let mono = mj_prop(val, "mono").and_then(MiniJson::as_bool).unwrap_or(false);
                let mut val_el = div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground);
                if mono {
                    val_el = val_el.font_family(theme.font_mono.clone());
                }
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(10.))
                    .w_full()
                    .py(px(2.))
                    .child(
                        div()
                            .w(px(crate::grow(theme.scale, 110.)))
                            .flex_none()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(key),
                    )
                    .child(val_el.child(value))
                    .into_any_element()
            }
            "divider" | "separator" | "hr" => div()
                .my(px(4.))
                .h(px(1.))
                .w_full()
                .bg(theme.border_soft)
                .into_any_element(),
            "callout" | "alert" | "banner" => {
                let tone = mj_prop(val, "tone")
                    .or_else(|| mj_prop(val, "variant"))
                    .and_then(MiniJson::as_str);
                let (bg, border, fg) = mj_tone_colors(tone, theme);
                let lead_icon = mj_prop(val, "icon")
                    .and_then(mj_icon_name)
                    .unwrap_or_else(|| mj_tone_icon(tone).to_owned());
                let title = mj_prop(val, "title").and_then(mj_text);
                let msg = mj_prop(val, "message")
                    .or_else(|| mj_prop(val, "text"))
                    .or_else(|| mj_prop(val, "body"))
                    .and_then(mj_text)
                    .unwrap_or_default();

                let mut body = div().flex().flex_col().flex_1().min_w_0().gap(px(3.));
                if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                    body = body.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(t),
                    );
                }
                if !msg.trim().is_empty() {
                    body = body.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .line_height(px(16.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(msg),
                    );
                }
                if let Some(children) = mj_prop(val, "children").and_then(MiniJson::as_array) {
                    for child in children {
                        body = body.child(self.render_plugin_dialog_node(
                            child, plugin_id, id_counter, theme, cx,
                        ));
                    }
                }
                div()
                    .flex()
                    .flex_row()
                    .w_full()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(border)
                    .bg(with_alpha(bg, 0.72))
                    .overflow_hidden()
                    .child(div().w(px(3.)).flex_none().bg(fg))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_start()
                            .flex_1()
                            .min_w_0()
                            .gap(px(8.))
                            .px(px(10.))
                            .py(px(8.))
                            .child(div().pt(px(1.)).child(icon(&lead_icon, 14., fg)))
                            .child(body),
                    )
                    .into_any_element()
            }
            "progress" => {
                let max = mj_prop(val, "max").and_then(MiniJson::as_f64);
                let frac = mj_prop(val, "value").and_then(MiniJson::as_f64).map(|raw| {
                    if let Some(m) = max.filter(|m| *m > 0.0) {
                        (raw / m).clamp(0.0, 1.0) as f32
                    } else if raw > 1.0 {
                        (raw / 100.0).clamp(0.0, 1.0) as f32
                    } else {
                        raw.clamp(0.0, 1.0) as f32
                    }
                });
                let label = mj_prop(val, "label")
                    .or_else(|| mj_prop(val, "text"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| "Progress".into());
                let (_, _, tone_fg) = mj_tone_colors(
                    mj_prop(val, "tone").and_then(MiniJson::as_str),
                    theme,
                );
                let fill = if mj_prop(val, "tone").is_some() {
                    tone_fg
                } else {
                    theme.primary
                };
                let pct = match frac {
                    Some(v) => format!("{}%", (v * 100.0).round() as u32),
                    None => "In progress".into(),
                };
                let track = match frac {
                    Some(v) => div()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .bg(theme.muted)
                        .overflow_hidden()
                        .child(div().h_full().w(relative(v)).rounded_full().bg(fill)),
                    None => div()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .bg(theme.muted)
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .h_full()
                                .w(relative(0.38))
                                .rounded_full()
                                .bg(with_alpha(fill, 0.55)),
                        ),
                };
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .w_full()
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_family(theme.font_mono.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(pct),
                            ),
                    )
                    .child(track)
                    .into_any_element()
            }
            "button" => {
                let label = mj_prop(val, "label")
                    .or_else(|| mj_prop(val, "text"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| "Run".into());
                let action_id = mj_event_handler(val, &["press", "click", "activate"])
                    .unwrap_or_else(|| label.to_ascii_lowercase());
                let disabled = mj_prop(val, "disabled")
                    .and_then(MiniJson::as_bool)
                    .unwrap_or(false);
                let variant = match mj_prop(val, "look")
                    .or_else(|| mj_prop(val, "variant"))
                    .and_then(MiniJson::as_str)
                    .map(|s| s.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("primary") => ButtonVariant::Primary,
                    Some("ghost" | "link") => ButtonVariant::Ghost,
                    Some("destructive" | "danger") => ButtonVariant::Danger,
                    _ => ButtonVariant::Outline,
                };
                let ic = mj_prop(val, "icon").and_then(mj_icon_name);
                let mut btn = button(
                    SharedString::from(format!("pdlg-btn-{nid}")),
                    label,
                    ic.as_deref(),
                    variant,
                    28.,
                    theme,
                );
                if disabled {
                    btn = btn.opacity(0.45);
                } else {
                    let pid = plugin_id.to_owned();
                    btn = btn.on_click(cx.listener(move |this, _, _, cx| {
                        let p = pid.clone();
                        let a = action_id.clone();
                        this.state.update(cx, |st, cx| {
                            st.run_menu_action(
                                MenuAction::RunPluginAction {
                                    plugin_id: p,
                                    action_id: a,
                                },
                                cx,
                            );
                        });
                    }));
                }
                btn.into_any_element()
            }
            "toggle" | "switch" | "checkbox" => {
                let label = mj_prop(val, "label")
                    .or_else(|| mj_prop(val, "text"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| "Option".into());
                let initial = mj_prop(val, "checked")
                    .or_else(|| mj_prop(val, "on"))
                    .or_else(|| mj_prop(val, "value"))
                    .and_then(MiniJson::as_bool)
                    .unwrap_or(false);
                let action_id = mj_event_handler(val, &["toggle", "change", "press"])
                    .unwrap_or_else(|| format!("toggle:{nid}"));
                let disabled = mj_prop(val, "disabled")
                    .and_then(MiniJson::as_bool)
                    .unwrap_or(false);
                let skey = format!("tog:{nid}:{action_id}");
                let checked = self
                    .plugin_dialog_toggles
                    .get(&skey)
                    .copied()
                    .unwrap_or(initial);
                let next_checked = !checked;

                let mut sw = toggle_switch(
                    SharedString::from(format!("pdlg-tog-{nid}")),
                    checked,
                    theme,
                );
                if !disabled {
                    let pid = plugin_id.to_owned();
                    let aid = action_id.clone();
                    sw = sw.on_click(cx.listener(move |this, _, _, cx| {
                        this.plugin_dialog_toggles.insert(skey.clone(), next_checked);
                        let p = pid.clone();
                        let a = aid.clone();
                        this.state.update(cx, |st, cx| {
                            st.run_menu_action(
                                MenuAction::RunPluginAction {
                                    plugin_id: p,
                                    action_id: a,
                                },
                                cx,
                            );
                        });
                        cx.notify();
                    }));
                }
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .py(px(2.))
                    .when(disabled, |d| d.opacity(0.5))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.foreground)
                            .child(label),
                    )
                    .child(sw)
                    .into_any_element()
            }
            "select" | "radio-group" | "segmented" => {
                let label = mj_prop(val, "label").and_then(mj_text);
                let action_id = mj_event_handler(val, &["change", "select", "press"])
                    .unwrap_or_else(|| format!("select:{nid}"));
                let disabled = mj_prop(val, "disabled")
                    .and_then(MiniJson::as_bool)
                    .unwrap_or(false);
                let skey = format!("sel:{nid}:{action_id}");
                let mut opts: Vec<(String, String)> = Vec::new();
                if let Some(arr) = mj_prop(val, "options")
                    .or_else(|| mj_prop(val, "choices"))
                    .and_then(MiniJson::as_array)
                {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            opts.push((s.to_owned(), s.to_owned()));
                        } else if item.is_object() {
                            let v = item
                                .get("value")
                                .or_else(|| item.get("id"))
                                .and_then(mj_text);
                            let l = item
                                .get("label")
                                .or_else(|| item.get("text"))
                                .and_then(mj_text);
                            if let Some(v_str) = v.or_else(|| l.clone()) {
                                opts.push((v_str.clone(), l.unwrap_or(v_str)));
                            }
                        }
                    }
                }
                let active = self
                    .plugin_dialog_selects
                    .get(&skey)
                    .cloned()
                    .or_else(|| {
                        mj_prop(val, "value")
                            .or_else(|| mj_prop(val, "selected"))
                            .and_then(mj_text)
                    })
                    .or_else(|| opts.first().map(|(v, _)| v.clone()));

                let mut wrap = div().flex().flex_col().w_full().gap(px(5.));
                if let Some(l) = label.filter(|s| !s.trim().is_empty()) {
                    wrap = wrap.child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(l),
                    );
                }
                let mut pills = div().flex().flex_row().flex_wrap().gap(px(5.)).w_full();
                let hover_bg = theme.accent;
                for (oidx, (oval, olabel)) in opts.into_iter().enumerate() {
                    let selected = active.as_deref() == Some(oval.as_str());
                    let (bg, border, fg) = if selected {
                        (theme.primary_tint, theme.primary_line, theme.primary_deep)
                    } else {
                        (theme.card, theme.border, theme.foreground)
                    };
                    let mut pill = div()
                        .id(SharedString::from(format!("pdlg-sel-{nid}-{oidx}")))
                        .flex()
                        .flex_none()
                        .h(px(crate::grow(theme.scale, 25.)))
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .px(px(10.))
                        .when(disabled, |d| d.opacity(0.45))
                        .when(!disabled && !selected, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .when(!disabled && selected, |d| d.cursor_pointer())
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(fg)
                                .child(olabel),
                        );
                    if !disabled {
                        let k = skey.clone();
                        let chosen = oval.clone();
                        let pid = plugin_id.to_owned();
                        let aid = action_id.clone();
                        pill = pill.on_click(cx.listener(move |this, _, _, cx| {
                            this.plugin_dialog_selects.insert(k.clone(), chosen.clone());
                            let p = pid.clone();
                            let a = aid.clone();
                            this.state.update(cx, |st, cx| {
                                st.run_menu_action(
                                    MenuAction::RunPluginAction {
                                        plugin_id: p,
                                        action_id: a,
                                    },
                                    cx,
                                );
                            });
                            cx.notify();
                        }));
                    }
                    pills = pills.child(pill);
                }
                wrap.child(pills).into_any_element()
            }
            "tabs" => {
                let raw_tabs = mj_prop(val, "tabs")
                    .or_else(|| mj_prop(val, "items"))
                    .and_then(MiniJson::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if raw_tabs.is_empty() {
                    return div().into_any_element();
                }
                let child_panels = mj_prop(val, "children")
                    .and_then(MiniJson::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let tab_keys: Vec<(String, String)> = raw_tabs
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let k = t
                            .get("key")
                            .or_else(|| t.get("id"))
                            .and_then(mj_text)
                            .unwrap_or_else(|| format!("tab-{i}"));
                        let l = t
                            .get("label")
                            .or_else(|| t.get("title"))
                            .and_then(mj_text)
                            .unwrap_or_else(|| k.clone());
                        (k, l)
                    })
                    .collect();
                let skey = format!("tabs:{nid}");
                let active_key = self
                    .plugin_dialog_tabs
                    .get(&skey)
                    .cloned()
                    .filter(|k| tab_keys.iter().any(|(tk, _)| tk == k))
                    .or_else(|| {
                        mj_prop(val, "selected")
                            .or_else(|| mj_prop(val, "active"))
                            .and_then(mj_text)
                            .filter(|k| tab_keys.iter().any(|(tk, _)| tk == k))
                    })
                    .unwrap_or_else(|| tab_keys[0].0.clone());

                let mut strip = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(3.))
                    .w_full()
                    .rounded(px(7.))
                    .bg(theme.muted)
                    .p(px(3.));
                let hover_bg = with_alpha(theme.background, 0.7);
                for (tidx, (tkey, tlabel)) in tab_keys.iter().enumerate() {
                    let is_active = *tkey == active_key;
                    let k = skey.clone();
                    let next = tkey.clone();
                    strip = strip.child(
                        div()
                            .id(SharedString::from(format!("pdlg-tab-{nid}-{tidx}")))
                            .flex()
                            .flex_none()
                            .h(px(crate::grow(theme.scale, 24.)))
                            .items_center()
                            .rounded(px(5.))
                            .px(px(9.))
                            .cursor_pointer()
                            .when(is_active, |d| {
                                d.bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border_soft)
                            })
                            .when(!is_active, |d| d.hover(move |s| s.bg(hover_bg)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.plugin_dialog_tabs.insert(k.clone(), next.clone());
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(if is_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if is_active {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(tlabel.clone()),
                            ),
                    );
                }

                let active_idx = tab_keys
                    .iter()
                    .position(|(k, _)| *k == active_key)
                    .unwrap_or(0);
                let panel_node = raw_tabs
                    .get(active_idx)
                    .and_then(|t| t.get("content").or_else(|| t.get("body")))
                    .or_else(|| child_panels.get(active_idx));

                let mut out = div().flex().flex_col().w_full().gap(px(8.)).child(strip);
                if let Some(pnode) = panel_node {
                    let body = if pnode.is_object() {
                        self.render_plugin_dialog_node(pnode, plugin_id, id_counter, theme, cx)
                    } else {
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.foreground)
                            .child(mj_text(pnode).unwrap_or_default())
                            .into_any_element()
                    };
                    out = out.child(
                        div()
                            .w_full()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.card)
                            .p(px(9.))
                            .child(body),
                    );
                }
                out.into_any_element()
            }
            "table" => {
                let mut cols: Vec<(String, String)> = Vec::new();
                if let Some(arr) = mj_prop(val, "columns")
                    .or_else(|| mj_prop(val, "headers"))
                    .and_then(MiniJson::as_array)
                {
                    for (i, c) in arr.iter().enumerate() {
                        if let Some(s) = c.as_str() {
                            cols.push((s.to_owned(), s.to_owned()));
                        } else if c.is_object() {
                            let k = c
                                .get("key")
                                .or_else(|| c.get("id"))
                                .and_then(mj_text)
                                .unwrap_or_else(|| format!("col-{i}"));
                            let l = c
                                .get("label")
                                .or_else(|| c.get("title"))
                                .and_then(mj_text)
                                .unwrap_or_else(|| k.clone());
                            cols.push((k, l));
                        }
                    }
                }
                let mut table = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
                    .overflow_hidden();

                if !cols.is_empty() {
                    let mut head = div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .bg(theme.muted)
                        .border_b_1()
                        .border_color(theme.border_soft)
                        .px(px(8.))
                        .py(px(5.))
                        .gap(px(8.));
                    for (_, label) in &cols {
                        head = head.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(label.clone()),
                        );
                    }
                    table = table.child(head);
                }

                if let Some(rows) = mj_prop(val, "rows").and_then(MiniJson::as_array) {
                    for (ridx, r) in rows.iter().enumerate() {
                        let cells: Vec<String> = if let Some(arr) = r.as_array() {
                            arr.iter().map(|c| mj_text(c).unwrap_or_default()).collect()
                        } else if let Some(carr) = r.get("cells").and_then(MiniJson::as_array) {
                            carr.iter()
                                .map(|c| {
                                    c.get("text")
                                        .or_else(|| c.get("value"))
                                        .and_then(mj_text)
                                        .or_else(|| mj_text(c))
                                        .unwrap_or_default()
                                })
                                .collect()
                        } else {
                            cols.iter()
                                .map(|(k, _)| r.get(k).and_then(mj_text).unwrap_or_default())
                                .collect()
                        };
                        let mut row_el = div()
                            .flex()
                            .flex_row()
                            .w_full()
                            .px(px(8.))
                            .py(px(5.))
                            .gap(px(8.))
                            .when(ridx > 0, |d| d.border_t_1().border_color(theme.border_soft))
                            .when(ridx % 2 == 1, |d| d.bg(with_alpha(theme.muted, 0.45)));
                        for cell in cells {
                            row_el = row_el.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(cell),
                            );
                        }
                        table = table.child(row_el);
                    }
                }
                table.into_any_element()
            }
            "code" | "code-block" => {
                let source = mj_prop(val, "source")
                    .or_else(|| mj_prop(val, "code"))
                    .or_else(|| mj_prop(val, "text"))
                    .and_then(mj_text)
                    .unwrap_or_default();
                let lang = mj_prop(val, "language")
                    .or_else(|| mj_prop(val, "lang"))
                    .and_then(MiniJson::as_str)
                    .unwrap_or("Code")
                    .to_owned();
                let hover_bg = with_alpha(theme.foreground, 0.08);
                let src_copy = source.clone();

                let mut body = div().flex().flex_col().w_full().px(px(9.)).py(px(7.)).gap(px(1.));
                for line in source.lines() {
                    body = body.child(
                        div()
                            .font_family(theme.font_mono.clone())
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.foreground)
                            .child(if line.is_empty() {
                                " ".to_owned()
                            } else {
                                line.to_owned()
                            }),
                    );
                }

                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(theme.border_soft)
                            .bg(with_alpha(theme.background, 0.6))
                            .px(px(8.))
                            .py(px(4.))
                            .child(
                                div()
                                    .text_size(px(10. * theme.scale))
                                    .font_family(theme.font_mono.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(lang),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("pdlg-code-copy-{nid}")))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .rounded(px(4.))
                                    .px(px(6.))
                                    .py(px(2.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            src_copy.clone(),
                                        ));
                                        this.state.update(cx, |st, cx| {
                                            st.toast(
                                                "Copied code to clipboard",
                                                None,
                                                ToastKind::Success,
                                                cx,
                                            );
                                        });
                                    }))
                                    .child(icon("copy", 10.5, theme.muted_foreground))
                                    .child(
                                        div()
                                            .text_size(px(10.5 * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child("Copy"),
                                    ),
                            ),
                    )
                    .child(body)
                    .into_any_element()
            }
            "canvas" => {
                let h = mj_prop(val, "height")
                    .and_then(MiniJson::as_f64)
                    .unwrap_or(110.0)
                    .clamp(36.0, 280.0) as f32;
                let mut wrap = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(6.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
                    .p(px(8.));
                if let Some(t) = mj_prop(val, "title").and_then(mj_text) {
                    wrap = wrap.child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(t),
                    );
                }
                let mut items: Vec<&MiniJson> = Vec::new();
                for k in ["ops", "commands", "bars"] {
                    if let Some(arr) = mj_prop(val, k).and_then(MiniJson::as_array) {
                        items.extend(arr.iter());
                    }
                }
                let bars: Vec<(&MiniJson, f32)> = items
                    .iter()
                    .filter_map(|it| {
                        let op = it
                            .get("op")
                            .or_else(|| it.get("kind"))
                            .or_else(|| it.get("type"))
                            .and_then(MiniJson::as_str);
                        if op == Some("bar") || (op.is_none() && it.get("value").is_some()) {
                            let v = it.get("value").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                            Some((*it, v))
                        } else {
                            None
                        }
                    })
                    .collect();
                if !bars.is_empty() {
                    let max_v = bars
                        .iter()
                        .map(|(it, v)| {
                            it.get("max")
                                .and_then(MiniJson::as_f64)
                                .map(|m| m as f32)
                                .unwrap_or(*v)
                        })
                        .fold(0.0f32, f32::max)
                        .max(1.0);
                    for (bidx, (it, v)) in bars.iter().enumerate() {
                        let lbl = it
                            .get("label")
                            .or_else(|| it.get("name"))
                            .and_then(mj_text)
                            .unwrap_or_default();
                        let denom = it
                            .get("max")
                            .and_then(MiniJson::as_f64)
                            .map(|m| m as f32)
                            .unwrap_or(max_v)
                            .max(1.0);
                        let frac = (*v / denom).clamp(0.0, 1.0);
                        let bar_col = if bidx % 2 == 0 {
                            theme.primary
                        } else {
                            theme.success_foreground
                        };
                        wrap = wrap.child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .flex()
                                        .justify_between()
                                        .text_size(px(11. * theme.scale))
                                        .text_color(theme.foreground)
                                        .child(lbl)
                                        .child(format!("{:.0}", v)),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(6.))
                                        .rounded_full()
                                        .bg(theme.muted)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(frac))
                                                .rounded_full()
                                                .bg(bar_col),
                                        ),
                                ),
                        );
                    }
                }
                let mut surface = div()
                    .relative()
                    .w_full()
                    .h(px(h))
                    .rounded(px(5.))
                    .bg(with_alpha(theme.muted, 0.4))
                    .overflow_hidden();
                let mut has_prim = false;
                for it in &items {
                    let op = it
                        .get("op")
                        .or_else(|| it.get("kind"))
                        .or_else(|| it.get("type"))
                        .and_then(MiniJson::as_str);
                    let col = mj_resolve_color(
                        it.get("color")
                            .or_else(|| it.get("fill"))
                            .or_else(|| it.get("style").and_then(|s| s.get("fill")))
                            .and_then(mj_color_str)
                            .as_deref(),
                        theme,
                        theme.primary,
                    );
                    match op {
                        Some("rect" | "box") => {
                            has_prim = true;
                            let x = it.get("x").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                            let y = it.get("y").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                            let rw = it
                                .get("width")
                                .or_else(|| it.get("w"))
                                .and_then(MiniJson::as_f64)
                                .unwrap_or(16.0) as f32;
                            let rh = it
                                .get("height")
                                .or_else(|| it.get("h"))
                                .and_then(MiniJson::as_f64)
                                .unwrap_or(16.0) as f32;
                            surface = surface.child(
                                div()
                                    .absolute()
                                    .left(px(x))
                                    .top(px(y))
                                    .w(px(rw.max(1.0)))
                                    .h(px(rh.max(1.0)))
                                    .rounded(px(2.))
                                    .bg(col),
                            );
                        }
                        Some("circle" | "dot" | "ellipse") => {
                            has_prim = true;
                            let cx_p = it
                                .get("cx")
                                .or_else(|| it.get("x"))
                                .and_then(MiniJson::as_f64)
                                .unwrap_or(0.0) as f32;
                            let cy_p = it
                                .get("cy")
                                .or_else(|| it.get("y"))
                                .and_then(MiniJson::as_f64)
                                .unwrap_or(0.0) as f32;
                            let r = it
                                .get("r")
                                .or_else(|| it.get("rx"))
                                .and_then(MiniJson::as_f64)
                                .unwrap_or(4.0) as f32;
                            surface = surface.child(
                                div()
                                    .absolute()
                                    .left(px(cx_p - r))
                                    .top(px(cy_p - r))
                                    .w(px(r * 2.0))
                                    .h(px(r * 2.0))
                                    .rounded_full()
                                    .bg(col),
                            );
                        }
                        Some("text") => {
                            has_prim = true;
                            let x = it.get("x").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                            let y = it.get("y").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                            let txt = it.get("text").and_then(mj_text).unwrap_or_default();
                            surface = surface.child(
                                div()
                                    .absolute()
                                    .left(px(x))
                                    .top(px(y))
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(txt),
                            );
                        }
                        _ => {}
                    }
                }
                if has_prim {
                    wrap = wrap.child(surface);
                }
                wrap.into_any_element()
            }
            "embed" | "web-view" | "webview" => {
                let url = mj_prop(val, "url")
                    .or_else(|| mj_prop(val, "src"))
                    .and_then(MiniJson::as_str)
                    .or_else(|| {
                        mj_prop(val, "source").and_then(|s| {
                            s.as_str().or_else(|| s.get("url").and_then(MiniJson::as_str))
                        })
                    })
                    .map(str::to_owned);
                let title = mj_prop(val, "title")
                    .or_else(|| mj_prop(val, "label"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| "Embedded View".into());
                let summary = mj_prop(val, "summary")
                    .or_else(|| mj_prop(val, "description"))
                    .and_then(mj_text);
                let safe_url = url
                    .as_deref()
                    .filter(|u| mj_is_safe_http_url(u))
                    .map(str::to_owned);

                let mut card = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(5.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
                    .p(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(icon("globe", 13.5, theme.primary_deep))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(title),
                            ),
                    );
                if let Some(ref u) = url {
                    card = card.child(
                        div()
                            .font_family(theme.font_mono.clone())
                            .text_size(px(10.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(u.clone()),
                    );
                }
                if let Some(s) = summary {
                    card = card.child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .child(s),
                    );
                }
                if let Some(href) = safe_url {
                    card = card.child(
                        div().flex().justify_end().child(
                            button(
                                SharedString::from(format!("pdlg-embed-open-{nid}")),
                                "Open in Tab",
                                Some("external-link"),
                                ButtonVariant::Primary,
                                26.,
                                theme,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(err) = open_browser_url(&href, cx) {
                                    this.state.update(cx, |st, cx| {
                                        st.toast(
                                            "Could not open page",
                                            Some(err),
                                            ToastKind::Error,
                                            cx,
                                        );
                                    });
                                }
                            })),
                        ),
                    );
                }
                card.into_any_element()
            }
            "slider" => {
                let label = mj_prop(val, "label")
                    .and_then(mj_text)
                    .unwrap_or_else(|| "Value".into());
                let min = mj_prop(val, "min").and_then(MiniJson::as_f64).unwrap_or(0.0) as f32;
                let max = mj_prop(val, "max")
                    .and_then(MiniJson::as_f64)
                    .map(|m| m as f32)
                    .filter(|m| *m > min)
                    .unwrap_or(min + 100.0);
                let initial = mj_prop(val, "value")
                    .and_then(MiniJson::as_f64)
                    .map(|v| (v as f32).clamp(min, max))
                    .unwrap_or(min);
                let step = mj_prop(val, "step")
                    .and_then(MiniJson::as_f64)
                    .map(|s| (s as f32).max(0.1))
                    .unwrap_or(((max - min) / 10.0).max(0.5));
                let skey = format!("sld:{nid}");
                let current = self
                    .plugin_dialog_sliders
                    .get(&skey)
                    .copied()
                    .unwrap_or(initial)
                    .clamp(min, max);
                let frac = ((current - min) / (max - min)).clamp(0.0, 1.0);
                let dec_v = (current - step).clamp(min, max);
                let inc_v = (current + step).clamp(min, max);
                let k1 = skey.clone();
                let k2 = skey;

                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(px(11.5 * theme.scale))
                            .child(label)
                            .child(format!("{current:.0}")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                button(
                                    SharedString::from(format!("pdlg-sld-dec-{nid}")),
                                    "−",
                                    None,
                                    ButtonVariant::Outline,
                                    22.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.plugin_dialog_sliders.insert(k1.clone(), dec_v);
                                    cx.notify();
                                })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(theme.muted)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(frac))
                                            .rounded_full()
                                            .bg(theme.primary),
                                    ),
                            )
                            .child(
                                button(
                                    SharedString::from(format!("pdlg-sld-inc-{nid}")),
                                    "+",
                                    None,
                                    ButtonVariant::Outline,
                                    22.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.plugin_dialog_sliders.insert(k2.clone(), inc_v);
                                    cx.notify();
                                })),
                            ),
                    )
                    .into_any_element()
            }
            "accordion" | "disclosure" | "section" | "collapsible" => {
                let title = mj_prop(val, "title")
                    .or_else(|| mj_prop(val, "label"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| "Details".into());
                let default_open = mj_prop(val, "open")
                    .or_else(|| mj_prop(val, "expanded"))
                    .and_then(MiniJson::as_bool)
                    .unwrap_or(false);
                let skey = format!("acc:{nid}:{title}");
                let is_open = self
                    .plugin_dialog_accordions
                    .get(&skey)
                    .copied()
                    .unwrap_or(default_open);
                let next_open = !is_open;
                let hover_bg = with_alpha(theme.foreground, 0.04);
                let glass = theme.glass;

                let mut card = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
                    .overflow_hidden()
                    .child(
                        div()
                            .id(SharedString::from(format!("pdlg-acc-{nid}")))
                            .relative()
                            .flex()
                            .w_full()
                            .items_center()
                            .gap(px(6.))
                            .px(px(9.))
                            .py(px(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .active(move |s| {
                                s.bg(glass.accordion_pressed_fill(hover_bg))
                                    .shadow(glass.accordion_pressed_shadows())
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.plugin_dialog_accordions
                                    .insert(skey.clone(), next_open);
                                cx.notify();
                            }))
                            .child(icon(
                                if is_open {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                },
                                12.,
                                theme.muted_foreground,
                            ))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(title),
                            ),
                    );
                if is_open {
                    let mut body = div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .border_t_1()
                        .border_color(theme.border_soft)
                        .bg(theme.background)
                        .px(px(9.))
                        .py(px(8.));
                    if let Some(children) = mj_prop(val, "children").and_then(MiniJson::as_array) {
                        for child in children {
                            body = body.child(self.render_plugin_dialog_node(
                                child, plugin_id, id_counter, theme, cx,
                            ));
                        }
                    } else if let Some(b) =
                        mj_prop(val, "body").or_else(|| mj_prop(val, "content"))
                    {
                        if b.is_object() {
                            body = body.child(self.render_plugin_dialog_node(
                                b, plugin_id, id_counter, theme, cx,
                            ));
                        } else if let Some(t) = mj_text(b) {
                            body = body.child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(t),
                            );
                        }
                    }
                    card = card.child(body);
                }
                card.into_any_element()
            }
            "empty-state" | "empty_state" | "emptystate" | "empty" => {
                let ic = mj_prop(val, "icon")
                    .and_then(mj_icon_name)
                    .unwrap_or_else(|| "inbox".into());
                let title = mj_prop(val, "title")
                    .or_else(|| mj_prop(val, "heading"))
                    .and_then(mj_text)
                    .unwrap_or_else(|| "Nothing to show".into());
                let sub = mj_prop(val, "subtitle")
                    .or_else(|| mj_prop(val, "description"))
                    .and_then(mj_text);
                let mut box_el = div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .w_full()
                    .gap(px(5.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(with_alpha(theme.muted, 0.55))
                    .px(px(14.))
                    .py(px(18.))
                    .child(icon(&ic, 20., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(title),
                    );
                if let Some(s) = sub {
                    box_el = box_el.child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(s),
                    );
                }
                box_el.into_any_element()
            }
            "link" => {
                let url = mj_prop(val, "url")
                    .or_else(|| mj_prop(val, "href"))
                    .and_then(MiniJson::as_str)
                    .or_else(|| {
                        mj_prop(val, "target")
                            .and_then(|t| t.get("url"))
                            .and_then(MiniJson::as_str)
                    })
                    .map(str::to_owned);
                let label = mj_prop(val, "label")
                    .or_else(|| mj_prop(val, "text"))
                    .and_then(mj_text)
                    .or_else(|| url.clone())
                    .unwrap_or_else(|| "Open link".into());
                let fg = theme.primary;
                let hover_fg = theme.primary_deep;
                div()
                    .id(SharedString::from(format!("pdlg-lnk-{nid}")))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .cursor_pointer()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .hover(move |s| s.text_color(hover_fg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(ref href) = url {
                            if mj_is_safe_http_url(href) {
                                let _ = open_browser_url(href, cx);
                            } else {
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        "Blocked unsafe link",
                                        Some("Only http and https links can be opened.".into()),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                            }
                        }
                    }))
                    .child(icon("external-link", 12., fg))
                    .child(div().underline().child(label))
                    .into_any_element()
            }
            "icon" => {
                let name = mj_prop(val, "icon")
                    .or_else(|| mj_prop(val, "name"))
                    .and_then(mj_icon_name)
                    .unwrap_or_else(|| "puzzle".into());
                let size = mj_prop(val, "size")
                    .and_then(MiniJson::as_f64)
                    .unwrap_or(14.0)
                    .clamp(10.0, 32.0) as f32;
                let fg = mj_resolve_color(
                    mj_prop(val, "color").and_then(mj_color_str).as_deref(),
                    theme,
                    theme.muted_foreground,
                );
                icon(&name, size, fg).into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    fn render_zotero_sign_in_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (oauth_listening, oauth_received) = {
            let st = self.state.read(cx);
            (
                st.oauth_callback_url.is_some(),
                st.oauth_last_payload.is_some(),
            )
        };
        let oauth_started = self.zotero_oauth_started || oauth_listening || oauth_received;

        let oauth_step = |num: &'static str, text: &'static str| {
            div()
                .flex()
                .items_start()
                .gap(px(7.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .size(px(crate::grow(theme.scale, 16.)))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme.primary_tint)
                        .text_size(px(10. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.primary_deep)
                        .child(num),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .line_height(px(16. * theme.scale))
                        .text_color(theme.secondary_foreground)
                        .child(text),
                )
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Sign in to Zotero", theme))
            .child(dialog_description(
                "Authorize Zinc in your browser to create a scoped Zotero sync key, or enter credentials manually.",
                theme,
            ))
            // Primary Browser OAuth Helper Card
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(9.))
                    .rounded(px(9.))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_soft)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                button(
                                    "dialog-zotero-oauth-btn",
                                    "Sign in via Browser (OAuth)",
                                    Some("external-link"),
                                    ButtonVariant::Primary,
                                    32.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.zotero_oauth_started = true;
                                    let fh = this.dialog_input.read(cx).focus_handle(cx);
                                    window.focus(&fh, cx);
                                    this.state.update(cx, |st, cx| {
                                        st.start_zotero_oauth(cx);
                                    });
                                    cx.notify();
                                })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        button(
                                            "dialog-zotero-key-page-btn",
                                            "API Keys Page",
                                            Some("key-round"),
                                            ButtonVariant::Ghost,
                                            26.,
                                            theme,
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            match open_browser_url(ZOTERO_OAUTH_KEY_URL, cx) {
                                                Ok(()) => {
                                                    let fh = this.dialog_input.read(cx).focus_handle(cx);
                                                    window.focus(&fh, cx);
                                                    this.state.update(cx, |st, cx| {
                                                        st.toast(
                                                            "Opened Zotero API key page",
                                                            Some("Generate a key and paste it below.".into()),
                                                            ToastKind::Info,
                                                            cx,
                                                        );
                                                    });
                                                }
                                                Err(e) => {
                                                    this.state.update(cx, |st, cx| {
                                                        st.toast(
                                                            "Could not open system browser",
                                                            Some(e),
                                                            ToastKind::Error,
                                                            cx,
                                                        );
                                                    });
                                                }
                                            }
                                        })),
                                    )
                                    .when(oauth_started, |row| {
                                        row.child(
                                            div()
                                                .flex()
                                                .flex_none()
                                                .items_center()
                                                .gap(px(4.))
                                                .rounded_full()
                                                .bg(theme.background)
                                                .border_1()
                                                .border_color(theme.primary_line)
                                                .px(px(8.))
                                                .py(px(2.))
                                                .child(icon("circle-check", 11., theme.primary_deep))
                                                .child(
                                                    div()
                                                        .text_size(px(10.5 * theme.scale))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.primary_deep)
                                                        .child(if oauth_received {
                                                            "Authorized"
                                                        } else if oauth_listening {
                                                            "Listening…"
                                                        } else {
                                                            "Browser opened"
                                                        }),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(oauth_step(
                                "1",
                                "Sign in on zotero.org and review the pre-filled Zinc library & notes permissions.",
                            ))
                            .child(oauth_step(
                                "2",
                                "Click Save Key on Zotero to generate your private API key.",
                            ))
                            .child(oauth_step(
                                "3",
                                "Paste the key below, then click Connect.",
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().h(px(1.)).bg(theme.border_soft))
                    .child(
                        div()
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child("API KEY & WEBDAV CREDENTIALS"),
                    )
                    .child(div().flex_1().h(px(1.)).bg(theme.border_soft)),
            )
            .child(dialog_field_label(
                "Zotero API Key",
                theme,
                self.dialog_input.clone(),
            ))
            .child(dialog_field_label(
                "Zotero Username / User ID (optional, detected automatically)",
                theme,
                self.secondary_input.clone(),
            ))
            .child(dialog_field_label(
                "WebDAV URL (optional)",
                theme,
                self.tertiary_input.clone(),
            ))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-zotero-cancel",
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
                            "dialog-zotero-connect",
                            "Connect",
                            Some("refresh-cw"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_toasts(
        &self,
        toasts: &[ToastMessage],
        connector_notice: Option<&zn_ui_state::ConnectorSetupNotice>,
        integrations_busy: Option<&str>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut stack = div()
            .absolute()
            .bottom(px(16.))
            .right(px(16.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_w(px(crate::grow(theme.scale, 390.)));

        if let Some(notice) = connector_notice {
            stack = stack.child(self.render_connector_setup_notice(
                notice,
                integrations_busy,
                theme,
                cx,
            ));
        }

        for (slot, toast) in toasts.iter().take(TOAST_VISIBLE_LIMIT).enumerate() {
            let (ic_name, ic_color, border_color): (&'static str, Hsla, Hsla) = match toast.kind {
                ToastKind::Info => ("info", theme.primary, theme.border),
                ToastKind::Success => ("circle-check", theme.success_foreground, theme.border),
                ToastKind::Error => (
                    "circle-alert",
                    theme.destructive,
                    with_alpha(theme.destructive, 0.45),
                ),
            };
            let toast_id = toast.id;

            let mut text_col = div().flex().flex_col().flex_1().min_w_0().gap(px(2.)).child(
                div()
                    .text_size(px(13. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .child(toast.title.clone()),
            );

            if let Some(ref desc) = toast.description {
                text_col = text_col.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(desc.clone()),
                );
            }
            if let Some(ref phase) = toast.update_phase {
                text_col = text_col.child(self.render_update_notification_actions(
                    toast_id, phase, false, theme, cx,
                ));
            }

            stack = stack.child(
                div()
                    .id(("overlay-toast", toast_id as usize))
                    .debug_selector({
                        let selector = TOAST_DEBUG_SELECTORS[slot];
                        move || selector.to_owned()
                    })
                    .occlude()
                    .flex()
                    .min_w(px(240.))
                    .items_start()
                    .gap(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(border_color)
                    .bg(theme.popover)
                    .px(px(14.))
                    .py(px(10.))
                    .shadow(theme.raised_shadow())
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.dismiss_toast(toast_id, cx);
                        });
                    }))
                    .child(div().mt(px(1.)).flex_none().child(icon(ic_name, 16., ic_color)))
                    .child(text_col)
                    .child(
                        div()
                            .mt(px(2.))
                            .flex_none()
                            .child(icon("x", 12., theme.muted_foreground)),
                    ),
            );
        }

        stack
    }

    /// One action button for an update toast or notification tray row. Stopping propagation on
    /// both mouse-down and click prevents the outer toast or tray backdrop from firing.
    #[allow(clippy::too_many_arguments)]
    fn update_notification_action_button(
        &self,
        entry_id: u64,
        label: &'static str,
        icon_name: Option<&'static str>,
        variant: ButtonVariant,
        height_px: f32,
        selector: &'static str,
        action: PendingUpdateNotificationAction,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        button(
            (selector, entry_id as usize),
            label,
            icon_name,
            variant,
            height_px,
            theme,
        )
        .debug_selector(move || selector.to_owned())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.state.update(cx, |st, cx| {
                st.trigger_update_notification_action(entry_id, action, cx);
            });
        }))
    }

    /// Action buttons (and optional download progress bar) shared by update toasts and the
    /// notification tray. Every button stops propagation so outer toast/tray handlers never fire.
    fn render_update_notification_actions(
        &self,
        entry_id: u64,
        phase: &UpdateNotificationPhase,
        in_tray: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let btn_h = if in_tray { 22. } else { 24. };
        let mut container = div().flex().flex_col().gap(px(5.)).pt(px(4.)).w_full();
        let mut row = div().flex().flex_row().flex_wrap().items_center().gap(px(6.));

        let (dl_sel, restart_sel, details_sel, ignore_sel) = if in_tray {
            (
                "tray-update-notif-download",
                "tray-update-notif-restart",
                "tray-update-notif-details",
                "tray-update-notif-ignore",
            )
        } else {
            (
                "update-notif-download",
                "update-notif-restart",
                "update-notif-details",
                "update-notif-ignore",
            )
        };

        match phase {
            UpdateNotificationPhase::Available {
                manual_only: false, ..
            } => {
                row = row
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Download",
                        Some("download"),
                        ButtonVariant::Primary,
                        btn_h,
                        dl_sel,
                        PendingUpdateNotificationAction::Download,
                        theme,
                        cx,
                    ))
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Release notes",
                        None,
                        ButtonVariant::Outline,
                        btn_h,
                        details_sel,
                        PendingUpdateNotificationAction::OpenUpdatesSettings,
                        theme,
                        cx,
                    ))
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Ignore for now",
                        None,
                        ButtonVariant::Ghost,
                        btn_h,
                        ignore_sel,
                        PendingUpdateNotificationAction::IgnoreForNow,
                        theme,
                        cx,
                    ));
            }
            UpdateNotificationPhase::Available {
                manual_only: true, ..
            } => {
                row = row
                    .child(self.update_notification_action_button(
                        entry_id,
                        "View update",
                        Some("external-link"),
                        ButtonVariant::Primary,
                        btn_h,
                        details_sel,
                        PendingUpdateNotificationAction::OpenUpdatesSettings,
                        theme,
                        cx,
                    ))
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Ignore for now",
                        None,
                        ButtonVariant::Ghost,
                        btn_h,
                        ignore_sel,
                        PendingUpdateNotificationAction::IgnoreForNow,
                        theme,
                        cx,
                    ));
            }
            UpdateNotificationPhase::Downloading {
                received, total, ..
            } => {
                if *total > 0 {
                    let frac = (*received as f32 / *total as f32).clamp(0.0, 1.0);
                    container = container.child(
                        div()
                            .w_full()
                            .h(px(3.))
                            .rounded(px(2.))
                            .bg(with_alpha(theme.foreground, 0.12))
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .rounded(px(2.))
                                    .bg(theme.primary),
                            ),
                    );
                }
                row = row
                    .child(self.update_notification_action_button(
                        entry_id,
                        "View progress",
                        None,
                        ButtonVariant::Outline,
                        btn_h,
                        details_sel,
                        PendingUpdateNotificationAction::OpenUpdatesSettings,
                        theme,
                        cx,
                    ))
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Ignore for now",
                        None,
                        ButtonVariant::Ghost,
                        btn_h,
                        ignore_sel,
                        PendingUpdateNotificationAction::IgnoreForNow,
                        theme,
                        cx,
                    ));
            }
            UpdateNotificationPhase::ReadyToRestart {
                manual_only: false, ..
            } => {
                row = row
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Restart to Update",
                        Some("refresh-cw"),
                        ButtonVariant::Primary,
                        btn_h,
                        restart_sel,
                        PendingUpdateNotificationAction::RestartToUpdate,
                        theme,
                        cx,
                    ))
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Release notes",
                        None,
                        ButtonVariant::Outline,
                        btn_h,
                        details_sel,
                        PendingUpdateNotificationAction::OpenUpdatesSettings,
                        theme,
                        cx,
                    ))
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Ignore for now",
                        None,
                        ButtonVariant::Ghost,
                        btn_h,
                        ignore_sel,
                        PendingUpdateNotificationAction::IgnoreForNow,
                        theme,
                        cx,
                    ));
            }
            UpdateNotificationPhase::ReadyToRestart {
                manual_only: true, ..
            } => {
                row = row
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Open Updates",
                        None,
                        ButtonVariant::Primary,
                        btn_h,
                        details_sel,
                        PendingUpdateNotificationAction::OpenUpdatesSettings,
                        theme,
                        cx,
                    ))
                    .child(self.update_notification_action_button(
                        entry_id,
                        "Ignore for now",
                        None,
                        ButtonVariant::Ghost,
                        btn_h,
                        ignore_sel,
                        PendingUpdateNotificationAction::IgnoreForNow,
                        theme,
                        cx,
                    ));
            }
        }

        container.child(row)
    }

    fn render_connector_setup_notice(
        &self,
        notice: &zn_ui_state::ConnectorSetupNotice,
        integrations_busy: Option<&str>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let any_busy = integrations_busy.is_some();
        let busy_word = integrations_busy == Some("word");
        let busy_chrome = integrations_busy == Some("chrome");
        let close_hover = with_alpha(theme.foreground, 0.08);

        let mut actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .pt(px(4.));

        if notice.word_missing && notice.word_available {
            let label = if busy_word {
                "Installing Word…"
            } else {
                "Install Word add-in"
            };
            actions = actions.child(
                button(
                    "startup-notice-install-word",
                    label,
                    Some("download"),
                    ButtonVariant::Primary,
                    24.,
                    theme,
                )
                .when(any_busy, |d| d.opacity(0.55))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !any_busy {
                        this.state
                            .update(cx, |st, cx| st.run_word_addin_action(true, cx));
                    }
                })),
            );
        }

        if notice.browser_missing && notice.browser_available && cfg!(target_os = "windows") {
            let label = if busy_chrome {
                "Installing Zinc Connector…"
            } else {
                "Install Zinc Connector"
            };
            let variant = if notice.word_missing && notice.word_available {
                ButtonVariant::Outline
            } else {
                ButtonVariant::Primary
            };
            actions = actions.child(
                button(
                    "startup-notice-install-browser",
                    label,
                    Some("download"),
                    variant,
                    24.,
                    theme,
                )
                .when(any_busy, |d| d.opacity(0.55))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !any_busy {
                        this.state
                            .update(cx, |st, cx| st.run_browser_connector_action(true, cx));
                    }
                })),
            );
        }

        let open_variant =
            if (notice.word_missing && notice.word_available)
                || (notice.browser_missing
                    && notice.browser_available
                    && cfg!(target_os = "windows"))
            {
                ButtonVariant::Outline
            } else {
                ButtonVariant::Primary
            };
        actions = actions
            .child(
                button(
                    "startup-notice-open-settings",
                    "Integrations Settings",
                    Some("settings"),
                    open_variant,
                    24.,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.dismiss_connector_setup_notice(false, cx);
                        st.open_settings(Some("integrations"), cx);
                    });
                })),
            )
            .child(
                button(
                    "startup-notice-never-ask",
                    "Never ask again",
                    None,
                    ButtonVariant::Ghost,
                    24.,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.dismiss_connector_setup_notice(true, cx);
                    });
                })),
            );

        div()
            .id("overlay-connector-setup-notice")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(6.))
            .min_w(px(300.))
            .rounded(px(10.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .px(px(14.))
            .py(px(12.))
            .shadow(theme.raised_shadow())
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        div()
                            .mt(px(2.))
                            .child(icon("puzzle", 15., theme.primary)),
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
                                    .text_size(px(13. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.popover_foreground)
                                    .child(notice.title()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(notice.description()),
                            ),
                    )
                    .child(
                        div()
                            .id("startup-notice-dismiss")
                            .flex()
                            .size(px(20.))
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(close_hover))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| {
                                    st.dismiss_connector_setup_notice(false, cx);
                                });
                            }))
                            .child(icon("x", 12., theme.muted_foreground)),
                    ),
            )
            .child(actions)
    }

    /// Notification tray: the history above the status bar, newest first, with "Clear all" and a
    /// per-row dismiss. The backdrop closes it on a click outside; Escape closes it from the app.
    fn render_notification_tray(
        &self,
        notifications: &[NotificationEntry],
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let now_ms = notifications_now_ms();
        let hover_bg = with_alpha(theme.foreground, 0.06);

        let mut header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .px(px(10.))
            .py(px(7.))
            .border_b_1()
            .border_color(theme.border_soft)
            .child(
                div()
                    .text_size(px(11. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.popover_foreground)
                    .child("Notifications"),
            );

        if !notifications.is_empty() {
            header = header.child(
                div()
                    .id("notifications-clear-all")
                    .flex_none()
                    .rounded(px(4.))
                    .px(px(6.))
                    .py(px(2.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.state.update(cx, |st, cx| st.clear_notifications(cx));
                    }))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Clear all"),
                    ),
            );
        }

        let mut rows = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(1.))
            .px(px(4.))
            .py(px(4.));

        if notifications.is_empty() {
            rows = rows.child(
                div()
                    .px(px(8.))
                    .py(px(12.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("No notifications"),
            );
        }

        for entry in notifications {
            let (ic_name, ic_color) = match entry.kind {
                ToastKind::Info => ("info", theme.primary),
                ToastKind::Success => ("circle-check", theme.success_foreground),
                ToastKind::Error => ("circle-alert", theme.destructive),
            };
            let entry_id = entry.id;

            let mut text_col = div().flex().flex_col().flex_1().min_w_0().gap(px(1.)).child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .child(entry.title.clone()),
            );
            if let Some(desc) = &entry.description {
                text_col = text_col.child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(desc.clone()),
                );
            }
            if let Some(ref phase) = entry.update_phase {
                text_col = text_col.child(self.render_update_notification_actions(
                    entry_id, phase, true, theme, cx,
                ));
            }

            rows = rows.child(
                div()
                    .id(("notification-row", entry_id as usize))
                    .flex()
                    .flex_none()
                    .items_start()
                    .gap(px(8.))
                    .rounded(px(5.))
                    .px(px(6.))
                    .py(px(5.))
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(div().mt(px(1.)).flex_none().child(icon(ic_name, 14., ic_color)))
                    .child(text_col)
                    .child(
                        div()
                            .mt(px(1.))
                            .flex_none()
                            .text_size(px(10.5 * theme.scale))
                            .text_color(with_alpha(theme.muted_foreground, 0.85))
                            .whitespace_nowrap()
                            .child(entry.age_label(now_ms)),
                    )
                    .child(
                        div()
                            .id(("notification-dismiss", entry_id as usize))
                            .mt(px(1.))
                            .flex_none()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.update(cx, |st, cx| st.dismiss_notification(entry_id, cx));
                            }))
                            .child(icon("x", 12., theme.muted_foreground)),
                    ),
            );
        }

        let panel = div()
            .id("notification-tray-panel")
            .occlude()
            .absolute()
            .bottom(px(28.))
            .right(px(8.))
            .w(px(crate::grow(theme.scale, 320.)))
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.raised_shadow())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(
                div()
                    .id("plugin-permission-rows")
                    .occlude()
                    .flex()
                    .flex_col()
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .child(rows),
            );

        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("notification-tray-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.update(cx, |st, cx| st.close_notification_tray(cx));
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.update(cx, |st, cx| st.close_notification_tray(cx));
                        }),
                    ),
            )
            .child(panel)
    }
}

impl Render for OverlayHostView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn dialog_title(title: &str, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(15. * theme.scale))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.popover_foreground)
        .child(SharedString::from(title.to_owned()))
}

#[derive(Clone)]
enum SwitcherOpenTarget {
    Tab(ActiveTab),
    ExtraLibrary(String),
}

struct SwitcherOpenEntry {
    target: SwitcherOpenTarget,
    title: String,
    icon: &'static str,
    kind: &'static str,
    is_active: bool,
    is_pinned: bool,
    is_split: bool,
}

struct SwitcherClosedEntry {
    history_index: usize,
    title: String,
    icon: &'static str,
    kind: &'static str,
}

fn tabs_switcher_badge(
    label: &str,
    bg: Hsla,
    fg: Hsla,
    theme: &ThemeTokens,
) -> impl IntoElement {
    div()
        .flex_none()
        .rounded(px(4.))
        .bg(bg)
        .px(px(6.))
        .py(px(2.))
        .text_size(px(10.5 * theme.scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .child(SharedString::from(label.to_owned()))
}

fn switcher_reader_tab_icon(content_type: &str) -> &'static str {
    if is_web_snapshot_content_type(content_type) {
        return "globe";
    }
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("epub") {
        "book-open"
    } else if ct.contains("web") {
        "globe"
    } else if ct.starts_with("image/") {
        "image"
    } else {
        "file-text"
    }
}

fn fold_for_search(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        // Skip Unicode combining diacritical marks.
        if ('\u{0300}'..='\u{036f}').contains(&ch) {
            continue;
        }
        let mapped = match ch {
            'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'Ā' | 'ā'
            | 'Ă' | 'ă' | 'Ą' | 'ą' => "a",
            'Æ' | 'æ' => "ae",
            'Ç' | 'ç' | 'Ć' | 'ć' | 'Č' | 'č' => "c",
            'Ď' | 'ď' | 'Đ' | 'đ' => "d",
            'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' | 'Ē' | 'ē' | 'Ė' | 'ė' | 'Ę' | 'ę'
            | 'Ě' | 'ě' => "e",
            'Ğ' | 'ğ' => "g",
            'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' | 'Ī' | 'ī' | 'Į' | 'į' | 'İ' | 'ı' => {
                "i"
            }
            'Ł' | 'ł' => "l",
            'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ň' | 'ň' => "n",
            'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ō' | 'ō'
            | 'Ő' | 'ő' => "o",
            'Œ' | 'œ' => "oe",
            'Ŕ' | 'ŕ' | 'Ř' | 'ř' => "r",
            'Ś' | 'ś' | 'Š' | 'š' | 'Ş' | 'ş' | 'Ș' | 'ș' => "s",
            'ß' => "ss",
            'Ť' | 'ť' | 'Ţ' | 'ţ' | 'Ț' | 'ț' => "t",
            'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' | 'Ū' | 'ū' | 'Ů' | 'ů' | 'Ű' | 'ű'
            | 'Ų' | 'ų' => "u",
            'Ý' | 'ý' | 'Ÿ' | 'ÿ' => "y",
            'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => "z",
            other => {
                for lc in other.to_lowercase() {
                    out.push(lc);
                }
                continue;
            }
        };
        out.push_str(mapped);
    }
    out
}

fn collect_tabs_switcher_entries(
    st: &AppState,
    folded_query: &str,
) -> (Vec<SwitcherOpenEntry>, Vec<SwitcherClosedEntry>) {
    let matches = |title: &str, kind: &str| -> bool {
        if folded_query.is_empty() {
            return true;
        }
        fold_for_search(title).contains(folded_query)
            || fold_for_search(kind).contains(folded_query)
    };

    let mut open_entries = Vec::new();
    for tab in st.all_tabs_in_order() {
        let (title, tab_icon, kind, is_active, is_pinned, is_split) = match &tab {
            ActiveTab::Library => (
                "Library".to_owned(),
                "library",
                "Library",
                st.active_tab == ActiveTab::Library && st.active_library_tab_id.is_none(),
                st.pinned_tabs.contains(&tab),
                st.tab_split
                    .as_ref()
                    .is_some_and(|s| s.primary == tab || s.secondary == tab),
            ),
            ActiveTab::Reader(id) => {
                let info = st.reader_tabs.iter().find(|t| t.id == *id);
                let title = info
                    .map(|t| t.title.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Reader")
                    .to_owned();
                let ic = info
                    .map(|t| switcher_reader_tab_icon(&t.content_type))
                    .unwrap_or("file-text");
                (
                    title,
                    ic,
                    "Reader",
                    st.active_tab == tab,
                    st.pinned_tabs.contains(&tab),
                    st.tab_split
                        .as_ref()
                        .is_some_and(|s| s.primary == tab || s.secondary == tab),
                )
            }
            ActiveTab::Note(id) => {
                let info = st.note_tabs.iter().find(|t| t.id == *id);
                let title = info
                    .map(|t| t.title.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Untitled Note")
                    .to_owned();
                (
                    title,
                    "file-pen",
                    "Note",
                    st.active_tab == tab,
                    st.pinned_tabs.contains(&tab),
                    st.tab_split
                        .as_ref()
                        .is_some_and(|s| s.primary == tab || s.secondary == tab),
                )
            }
            ActiveTab::NewTab(_) => (
                "New Tab".to_owned(),
                "sparkles",
                "New Tab",
                st.active_tab == tab,
                st.pinned_tabs.contains(&tab),
                st.tab_split
                    .as_ref()
                    .is_some_and(|s| s.primary == tab || s.secondary == tab),
            ),
            ActiveTab::Settings => (
                "Settings".to_owned(),
                "settings",
                "Settings",
                st.active_tab == tab,
                st.pinned_tabs.contains(&tab),
                st.tab_split
                    .as_ref()
                    .is_some_and(|s| s.primary == tab || s.secondary == tab),
            ),
        };

        if matches(&title, kind) {
            open_entries.push(SwitcherOpenEntry {
                target: SwitcherOpenTarget::Tab(tab.clone()),
                title,
                icon: tab_icon,
                kind,
                is_active,
                is_pinned,
                is_split,
            });
        }

        if tab == ActiveTab::Library {
            for lt in &st.extra_library_tabs {
                let lt_title = if lt.title.trim().is_empty() {
                    "Library".to_owned()
                } else {
                    lt.title.trim().to_owned()
                };
                if matches(&lt_title, "Library") {
                    open_entries.push(SwitcherOpenEntry {
                        target: SwitcherOpenTarget::ExtraLibrary(lt.id.clone()),
                        title: lt_title,
                        icon: "library",
                        kind: "Library",
                        is_active: st.active_tab == ActiveTab::Library
                            && st.active_library_tab_id.as_deref() == Some(lt.id.as_str()),
                        is_pinned: false,
                        is_split: false,
                    });
                }
            }
        }
    }

    let mut closed_entries = Vec::new();
    for (hist_idx, entry) in st.closed_tab_history.iter().enumerate().rev() {
        let (tab_icon, kind) = match &entry.tab {
            ActiveTab::Library => ("library", "Library"),
            ActiveTab::Reader(_) => {
                let ic = entry
                    .reader_info
                    .as_ref()
                    .map(|r| switcher_reader_tab_icon(&r.content_type))
                    .unwrap_or("file-text");
                (ic, "Reader")
            }
            ActiveTab::Note(_) => ("file-pen", "Note"),
            ActiveTab::NewTab(_) => ("sparkles", "New Tab"),
            ActiveTab::Settings => ("settings", "Settings"),
        };
        let title = if entry.title.trim().is_empty() {
            kind.to_owned()
        } else {
            entry.title.trim().to_owned()
        };
        if matches(&title, kind) {
            closed_entries.push(SwitcherClosedEntry {
                history_index: hist_idx,
                title,
                icon: tab_icon,
                kind,
            });
        }
    }

    (open_entries, closed_entries)
}

fn activate_switcher_open_entry(
    st: &mut AppState,
    target: SwitcherOpenTarget,
    cx: &mut Context<AppState>,
) {
    match target {
        SwitcherOpenTarget::Tab(tab) => {
            if tab == ActiveTab::Library {
                st.activate_library_tab(None, cx);
            }
            st.select_tab(tab, cx);
        }
        SwitcherOpenTarget::ExtraLibrary(id) => {
            st.activate_library_tab(Some(&id), cx);
        }
    }
}

fn reopen_closed_tab_at(st: &mut AppState, hist_idx: usize, cx: &mut Context<AppState>) {
    if hist_idx >= st.closed_tab_history.len() {
        return;
    }
    let entry = st.closed_tab_history.remove(hist_idx);
    st.closed_tab_history.push(entry);
    st.reopen_closed_tab(cx);
}

fn dialog_description(desc: &str, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(13. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(SharedString::from(desc.to_owned()))
}

fn dialog_field_label(
    label: &str,
    theme: &ThemeTokens,
    input: Entity<ZnTextInput>,
) -> impl IntoElement {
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

fn card_choice_row<T: Copy + Eq + 'static>(
    heading: gpui::Div,
    current: T,
    choices: &[(&'static str, &'static str, T)],
    theme: &ThemeTokens,
    state: &Entity<AppState>,
    select: fn(&mut AppState, T),
) -> gpui::Div {
    let mut bar = div()
        .flex()
        .flex_wrap()
        .gap(px(2.))
        .rounded(px(8.))
        .bg(theme.muted)
        .p(px(2.));
    let hover_bg = with_alpha(theme.foreground, 0.05);
    for &(id, label, value) in choices {
        let state = state.clone();
        let active = value == current;
        bar = bar.child(
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex()
                .h(px(crate::grow(theme.scale, 26.)))
                .items_center()
                .rounded(px(6.))
                .px(px(10.))
                .cursor_pointer()
                .text_size(px(12. * theme.scale))
                .text_color(theme.foreground)
                .when(active, |d| {
                    d.bg(theme.background)
                        .shadow(theme.sm_shadow())
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                .on_click(move |_, _, cx| {
                    state.update(cx, |st, cx| {
                        select(st, value);
                        st.save_prefs_now();
                        cx.notify();
                    });
                })
                .child(label),
        );
    }
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(heading)
        .child(bar)
}

fn customize_toggle_row(
    id: &'static str,
    label: &'static str,
    checked: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .text_color(theme.popover_foreground)
                .child(label),
        )
        .child(
            toggle_switch(id, checked, theme)
                .debug_selector(move || id.into())
                .on_click(on_toggle),
        )
}

/// When the sync in use last finished, as the UTC time it recorded: Zotero on this computer
/// when that is switched on, otherwise zotero.org.
fn last_synced_at(st: &AppState) -> Option<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let local = st.zotero_local_view();
        if local.on {
            return local.status.last_read_at;
        }
    }
    st.web_sync.last_finished_at().map(str::to_owned)
}

/// The "Last synced" value. A running sync has no time yet; a failed one keeps the time of the
/// last success, and the error shows in the status line above it.
fn last_synced_label(syncing: bool, finished_at: Option<&str>, now_ms: i64) -> String {
    match finished_at {
        _ if syncing => "Syncing now…".to_owned(),
        Some(at) => relative_time(now_ms, parse_date_ms(at), at.get(..10).unwrap_or(at)),
        None => "Not yet synced this session".to_owned(),
    }
}

/// `then_ms` seen from `now_ms`: "Just now" under a minute (also when it is ahead of this
/// computer's clock), then minutes, hours and days, and `date` once it is over a week old.
fn relative_time(now_ms: i64, then_ms: i64, date: &str) -> String {
    let minutes = now_ms.saturating_sub(then_ms) / 60_000;
    let (count, unit) = match minutes {
        ..1 => return "Just now".to_owned(),
        1..60 => (minutes, "minute"),
        60..1_440 => (minutes / 60, "hour"),
        1_440..=10_080 => (minutes / 1_440, "day"),
        _ => return date.to_owned(),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// Redraws the view at each `interval` until the returned task is dropped.
fn redraw_every(
    interval: std::time::Duration,
    cx: &mut Context<OverlayHostView>,
) -> gpui::Task<()> {
    cx.spawn(async move |this: WeakEntity<OverlayHostView>, cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(interval).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                return;
            }
        }
    })
}

fn dialog_identity_tag(dialog: &ActiveDialog) -> String {
    match dialog {
        ActiveDialog::NewCollection { parent_key, .. } => format!("new-col:{parent_key:?}"),
        ActiveDialog::RenameCollection { key, .. } => format!("rename-col:{key}"),
        ActiveDialog::NewItem { item_type } => format!("new-item:{item_type}"),
        ActiveDialog::AddByIdentifier => "add-id".into(),
        ActiveDialog::TagColorPicker { tag } => format!("tag-color:{tag}"),
        ActiveDialog::ConfirmEmptyTrash { count } => format!("empty-trash:{count}"),
        ActiveDialog::ConfirmDeleteCollection { key, .. } => format!("del-col:{key}"),
        ActiveDialog::ConfirmDeleteCollectionAndItems { key, .. } => {
            format!("del-col-items:{key}")
        }
        ActiveDialog::ConfirmDeleteTag { tag } => format!("del-tag:{tag}"),
        ActiveDialog::ConfirmDeleteSavedSearch { key, .. } => format!("del-search:{key}"),
        ActiveDialog::TrashConfirm(action) => format!("trash-confirm:{}", action.identity()),
        ActiveDialog::AddItems(add) => format!("add-items:{}", add.prompt.identity()),
        ActiveDialog::CustomizeCards => "customize-cards".into(),
        ActiveDialog::ImportFile => "import-file".into(),
        ActiveDialog::ExportLibrary { scope } => format!("export-lib:{scope}"),
        ActiveDialog::SavedSearchBuilder => "saved-search-builder".into(),
        ActiveDialog::EditSavedSearch { key } => format!("edit-saved-search:{key}"),
        ActiveDialog::RenameSavedSearch { key, .. } => format!("rename-saved-search:{key}"),
        ActiveDialog::RenameTag { tag } => format!("rename-tag:{tag}"),
        ActiveDialog::MergeTag { tag } => format!("merge-tag:{tag}"),
        ActiveDialog::CollectionStylePicker { key, tab } => format!("col-style:{key}:{tab}"),
        ActiveDialog::NewCollectionSection {
            assign_collection_key,
        } => format!("new-col-sec:{assign_collection_key:?}"),
        ActiveDialog::RenameCollectionSection { name } => format!("rename-col-sec:{name}"),
        ActiveDialog::ShortcutHelp => "shortcut-help".into(),
        ActiveDialog::WhatsNew => "whats-new".into(),
        ActiveDialog::DiagnosticReport => "diagnostic-report".into(),
        ActiveDialog::FirstRun => "first-run".into(),
        ActiveDialog::SyncStatus => "sync-status".into(),
        ActiveDialog::DuplicateMerge => "duplicate-merge".into(),
        ActiveDialog::PluginManager => "plugin-manager".into(),
        ActiveDialog::ZoteroSignIn => "zotero-sign-in".into(),
        ActiveDialog::PluginDialog {
            plugin_id, title, ..
        } => format!("plugin-dialog:{plugin_id}:{title}"),
        ActiveDialog::ConfirmBulkEdit { keys, .. } => format!("bulk-edit:{}", keys.join(",")),
        ActiveDialog::IntegrationDialog(pending) => {
            format!("integration-dialog:{}:{}", pending.kind, pending.id)
        }
        ActiveDialog::ReferenceUpdates => "reference-updates".into(),
        ActiveDialog::DocumentScanner => "document-scanner".into(),
        ActiveDialog::RenameAttachmentFile { keys, current_name } => {
            format!("rename-attachment-file:{}:{current_name}", keys.join(","))
        }
        ActiveDialog::ConfirmMoveAttachments {
            keys,
            target_dir,
            is_copy,
            ..
        } => format!(
            "confirm-move-attachments:{}:{is_copy}:{target_dir}",
            keys.join(",")
        ),
        ActiveDialog::ConfirmConvertToStored { keys, .. } => {
            format!("confirm-convert-to-stored:{}", keys.join(","))
        }
    }
}

#[allow(dead_code)]
fn parse_identifier_seed(raw: &str) -> (&'static str, String) {
    let trimmed = raw.trim();
    let stripped: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let is_isbn = (stripped.len() == 10 || stripped.len() == 13)
        && stripped
            .chars()
            .all(|c| c.is_ascii_digit() || c == 'X' || c == 'x');
    if is_isbn {
        ("book", format!("ISBN {trimmed}"))
    } else if trimmed.starts_with("10.") || trimmed.to_ascii_lowercase().contains("doi.org/") {
        ("journalArticle", format!("DOI {trimmed}"))
    } else if trimmed.to_ascii_lowercase().starts_with("arxiv:") {
        ("preprint", trimmed.to_owned())
    } else {
        ("journalArticle", trimmed.to_owned())
    }
}

fn mendeley_location_hint() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        r"%LOCALAPPDATA%\Mendeley Ltd\Mendeley Desktop\*.sqlite"
    }
    #[cfg(target_os = "macos")]
    {
        "~/Library/Application Support/Mendeley Desktop/*.sqlite"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "~/.local/share/data/Mendeley Ltd./Mendeley Desktop/*.sqlite"
    }
}

fn import_placeholder_for_format(fmt: &str) -> &'static str {
    match fmt {
        "mendeley" => mendeley_location_hint(),
        "sqlite" => "Path to your Zotero library file (zotero.sqlite)",
        "endnote" => "Path to library.enl, library.enlx, or library.Data",
        "citavi" => "Path to project.ctv6, project.ctv6bak, or project folder",
        "papers3" => "Path to Library.papers3 or Database.papersdb",
        "bibtex" => "Path to references.bib (BibTeX / JabRef / BibDesk)",
        "ris" => "Path to references.ris",
        "csljson" => "Path to library.json (CSL-JSON)",
        "endnote-xml" => "Path to library.xml (EndNote XML)",
        "enw" => "Path to references.enw (Refer / EndNote Tagged)",
        "csv" => "Path to library.csv (Zotero / ReadCube CSV)",
        "rdf" => "Path to library.rdf (Zotero RDF)",
        "pubmed-nbib" => "Path to pubmed.nbib (PubMed MEDLINE)",
        "mods" => "Path to library.xml (MODS)",
        _ => "Path to .bib, .ris, .enw, .csv, .json, .xml, .rdf, .nbib, .enl/.enlx, .ctv6, .papers3, Zotero, or Mendeley",
    }
}

fn detect_import_format_from_path(path: &Path, current_fmt: &str) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "bib" | "bibtex" | "biblatex" => "bibtex",
        "ris" => "ris",
        "enw" | "refer" => "enw",
        "csv" => "csv",
        "json" | "csljson" => "csljson",
        "rdf" => "rdf",
        "nbib" | "medline" => "pubmed-nbib",
        "mods" => "mods",
        "enl" | "enlx" | "data" | "eni" => "endnote",
        "ctv6" | "ctv5" | "ctv6bak" => "citavi",
        "papers3" | "papersdb" => "papers3",
        "xml" => {
            if current_fmt == "mods" {
                "mods"
            } else if current_fmt == "endnote-xml" {
                "endnote-xml"
            } else {
                "auto"
            }
        }
        "sqlite" | "db" => {
            if fname.contains("mendeley") || current_fmt == "mendeley" {
                "mendeley"
            } else {
                "sqlite"
            }
        }
        _ => "auto",
    }
}

#[cfg(any(target_arch = "wasm32", test))]
fn export_suggested_filename(fmt: &str) -> &'static str {
    match fmt {
        "bibtex" | "betterbibtex" => "library.bib",
        "ris" => "library.ris",
        "csljson" => "library.json",
        "csv" => "library.csv",
        _ => "library.bib",
    }
}

#[cfg(target_arch = "wasm32")]
fn default_export_dir(current_text: &str) -> PathBuf {
    #[cfg(target_arch = "wasm32")]
    {
        let trimmed = current_text.trim().trim_matches('"');
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
        return PathBuf::from(".");
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let trimmed = current_text.trim().trim_matches('"');
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_dir() {
                return p;
            }
            if let Some(parent) = p.parent() {
                if parent.is_dir() {
                    return parent.to_path_buf();
                }
            }
        }
        #[cfg(target_os = "windows")]
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                let docs = PathBuf::from(trimmed).join("Documents");
                if docs.is_dir() {
                    return docs;
                }
                return PathBuf::from(trimmed);
            }
        }
        #[cfg(not(target_os = "windows"))]
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                let docs = PathBuf::from(trimmed).join("Documents");
                if docs.is_dir() {
                    return docs;
                }
                return PathBuf::from(trimmed);
            }
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }
}

fn resolve_import_path(raw: &str, format: &str) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = format;
        raw.trim().trim_matches('"').to_owned()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut expanded = raw.trim().trim_matches('"').to_owned();
        if expanded.contains("%LOCALAPPDATA%") {
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                expanded = expanded.replace("%LOCALAPPDATA%", &local);
            }
        }
        if expanded.contains("%APPDATA%") {
            if let Ok(appdata) = std::env::var("APPDATA") {
                expanded = expanded.replace("%APPDATA%", &appdata);
            }
        }
        if expanded.contains("%USERPROFILE%") {
            if let Ok(profile) = std::env::var("USERPROFILE") {
                expanded = expanded.replace("%USERPROFILE%", &profile);
            }
        }
        if expanded.contains("$HOME") {
            if let Ok(home) = std::env::var("HOME") {
                expanded = expanded.replace("$HOME", &home);
            }
        }
        if let Some(rest) = expanded.strip_prefix("~/").or_else(|| expanded.strip_prefix(r"~\")) {
            let home_opt = std::env::var("HOME")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| std::env::var("USERPROFILE").ok().filter(|s| !s.trim().is_empty()));
            if let Some(home) = home_opt {
                expanded = PathBuf::from(home).join(rest).to_string_lossy().into_owned();
            }
        }
        if format == "mendeley"
            && (expanded.contains('*') || std::path::Path::new(&expanded).is_dir())
        {
            let dir = if expanded.contains('*') {
                std::path::Path::new(&expanded)
                    .parent()
                    .map(std::path::Path::to_path_buf)
            } else {
                Some(std::path::PathBuf::from(&expanded))
            };
            if let Some(dir_path) = dir {
                if let Ok(entries) = std::fs::read_dir(&dir_path) {
                    let mut candidates: Vec<std::path::PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.is_file()
                                && p.extension()
                                    .and_then(|e| e.to_str())
                                    .is_some_and(|e| e.eq_ignore_ascii_case("sqlite"))
                        })
                        .collect();
                    candidates.sort();
                    if let Some(first) = candidates.into_iter().next() {
                        return first.to_string_lossy().into_owned();
                    }
                }
            }
        }
        expanded
    }
}

pub(crate) fn open_browser_url(url: &str, cx: &gpui::App) -> Result<(), String> {
    let valid = zn_ui_theme::platform::validate_external_url(url)?;
    #[cfg(target_arch = "wasm32")]
    {
        cx.open_url(valid);
        Ok(())
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = cx;
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", valid])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(not(target_arch = "wasm32"), not(target_os = "windows")))]
    {
        let _ = cx;
        zn_ui_theme::platform::open_external_url(valid)
    }
}

// ---------------------------------------------------------------------------
// Zero-dependency JSON parser & helpers for ActiveDialog::PluginDialog
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum MiniJson {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<MiniJson>),
    Obj(Vec<(String, MiniJson)>),
}

impl MiniJson {
    fn is_object(&self) -> bool {
        matches!(self, MiniJson::Obj(_))
    }

    fn get(&self, key: &str) -> Option<&MiniJson> {
        match self {
            MiniJson::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            MiniJson::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            MiniJson::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            MiniJson::Num(n) => Some(*n),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&Vec<MiniJson>> {
        match self {
            MiniJson::Arr(arr) => Some(arr),
            _ => None,
        }
    }
}

struct MiniJsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> MiniJsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Option<MiniJson> {
        if depth > 64 {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => self.parse_string().map(MiniJson::Str),
            b't' => self.consume_lit(b"true").map(|()| MiniJson::Bool(true)),
            b'f' => self.consume_lit(b"false").map(|()| MiniJson::Bool(false)),
            b'n' => self.consume_lit(b"null").map(|()| MiniJson::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(MiniJson::Num),
            _ => None,
        }
    }

    fn consume_lit(&mut self, lit: &[u8]) -> Option<()> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Some(())
        } else {
            None
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(self.bytes.get(self.pos..self.pos + 4)?)
                                .ok()?;
                            let code = u32::from_str_radix(hex, 16).ok()?;
                            self.pos += 4;
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                        _ => return None,
                    }
                }
                _ => {
                    let start = self.pos - 1;
                    while self.pos < self.bytes.len()
                        && self.bytes[self.pos] != b'"'
                        && self.bytes[self.pos] != b'\\'
                    {
                        self.pos += 1;
                    }
                    let slice = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
                    out.push_str(slice);
                }
            }
        }
        None
    }

    fn parse_number(&mut self) -> Option<f64> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                self.pos += 1;
            } else {
                break;
            }
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse::<f64>()
            .ok()
    }

    fn parse_array(&mut self, depth: usize) -> Option<MiniJson> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(MiniJson::Arr(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(MiniJson::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Option<MiniJson> {
        self.pos += 1;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(MiniJson::Obj(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(MiniJson::Obj(entries));
                }
                _ => return None,
            }
        }
    }
}

fn parse_mini_json(input: &str) -> Option<MiniJson> {
    let trimmed = input.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let mut parser = MiniJsonParser::new(trimmed);
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos == parser.bytes.len() {
        Some(val)
    } else {
        None
    }
}

fn mj_prop<'a>(val: &'a MiniJson, key: &str) -> Option<&'a MiniJson> {
    val.get(key).or_else(|| val.get("props").and_then(|p| p.get(key)))
}

fn mj_text(val: &MiniJson) -> Option<String> {
    match val {
        MiniJson::Str(s) => Some(s.clone()),
        MiniJson::Num(n) => {
            if n.fract() == 0.0 {
                Some(format!("{}", *n as i64))
            } else {
                Some(n.to_string())
            }
        }
        MiniJson::Bool(b) => Some(b.to_string()),
        MiniJson::Obj(_) => val
            .get("fallback")
            .and_then(MiniJson::as_str)
            .or_else(|| val.get("text").and_then(MiniJson::as_str))
            .or_else(|| val.get("label").and_then(MiniJson::as_str))
            .or_else(|| val.get("id").and_then(MiniJson::as_str))
            .map(str::to_owned),
        _ => None,
    }
}

fn mj_icon_name(val: &MiniJson) -> Option<String> {
    match val {
        MiniJson::Str(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        MiniJson::Obj(_) => val
            .get("name")
            .and_then(MiniJson::as_str)
            .or_else(|| val.get("builtin").and_then(MiniJson::as_str))
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_owned()),
        _ => None,
    }
}

fn mj_color_str(val: &MiniJson) -> Option<String> {
    match val {
        MiniJson::Str(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        MiniJson::Obj(_) => val
            .get("token")
            .and_then(MiniJson::as_str)
            .or_else(|| val.get("light").and_then(MiniJson::as_str))
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_owned()),
        _ => None,
    }
}

fn mj_space_px(val: &MiniJson) -> Option<f32> {
    match val {
        MiniJson::Num(n) => {
            let f = *n as f32;
            if f <= 8.0 && f.fract() == 0.0 {
                Some((f * 4.0).clamp(0.0, 48.0))
            } else {
                Some(f.clamp(0.0, 48.0))
            }
        }
        MiniJson::Str(s) => s
            .trim()
            .strip_suffix("px")
            .unwrap_or(s.trim())
            .parse::<f32>()
            .ok()
            .map(|v| v.clamp(0.0, 48.0)),
        _ => None,
    }
}

fn mj_event_handler(val: &MiniJson, events: &[&str]) -> Option<String> {
    for key in ["actionId", "action_id", "action", "handler"] {
        if let Some(s) = mj_prop(val, key)
            .and_then(MiniJson::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(s.trim().to_owned());
        }
    }
    if let Some(on_obj) = mj_prop(val, "on") {
        for ev in events {
            if let Some(binding) = on_obj.get(ev) {
                if let Some(s) = binding.as_str().filter(|s| !s.trim().is_empty()) {
                    return Some(s.trim().to_owned());
                }
                if let Some(h) = binding
                    .get("handler")
                    .and_then(MiniJson::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    return Some(h.trim().to_owned());
                }
            }
        }
    }
    for key in ["id", "key", "name"] {
        if let Some(s) = mj_prop(val, key)
            .and_then(MiniJson::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(s.trim().to_owned());
        }
    }
    None
}

fn mj_tone_colors(tone: Option<&str>, theme: &ThemeTokens) -> (Hsla, Hsla, Hsla) {
    match tone.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("info" | "primary" | "accent") => {
            (theme.primary_soft, theme.primary_line, theme.primary_deep)
        }
        Some("success" | "ok" | "positive" | "green") => (
            theme.success,
            with_alpha(theme.success_foreground, 0.25),
            theme.success_foreground,
        ),
        Some("warning" | "warn" | "amber") => (
            theme.warning,
            with_alpha(theme.warning_foreground, 0.28),
            theme.warning_foreground,
        ),
        Some("error" | "danger" | "destructive" | "red") => (
            theme.error,
            with_alpha(theme.destructive, 0.35),
            theme.destructive,
        ),
        _ => (theme.muted, theme.border, theme.secondary_foreground),
    }
}

fn mj_tone_icon(tone: Option<&str>) -> &'static str {
    match tone.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("info" | "primary" | "accent") => "info",
        Some("success" | "ok" | "positive" | "green") => "circle-check",
        Some("warning" | "warn" | "amber") => "triangle-alert",
        Some("error" | "danger" | "destructive" | "red") => "circle-alert",
        _ => "bell",
    }
}

fn mj_resolve_color(color: Option<&str>, theme: &ThemeTokens, fallback: Hsla) -> Hsla {
    let Some(raw) = color else {
        return fallback;
    };
    let s = raw.trim();
    if s.starts_with('#') {
        return parse_hex_color(s).unwrap_or(fallback);
    }
    match s.to_ascii_lowercase().as_str() {
        "primary" | "palette-blue" => theme.primary,
        "primary-deep" => theme.primary_deep,
        "muted" | "muted-foreground" => theme.muted_foreground,
        "foreground" => theme.foreground,
        "success" | "success-foreground" => theme.success_foreground,
        "warning" | "warning-foreground" => theme.warning_foreground,
        "destructive" | "error" | "error-foreground" => theme.destructive,
        _ => fallback,
    }
}

fn mj_is_safe_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("https://") && trimmed.len() > "https://".len())
        || (lower.starts_with("http://") && trimmed.len() > "http://".len())
}

/// Strip the internal Unicode submenu/back markers (`‹`, `›`) from popup menu labels so only
/// the consistent Lucide SVG chevron icons (`chevron-left` / `chevron-right`) are drawn.
fn menu_row_presentation<'a>(
    label: &'a str,
    icon_name: Option<&'a str>,
) -> (&'a str, Option<&'a str>, bool) {
    if let Some(rest) = label.strip_prefix('‹') {
        return (rest.trim_start(), icon_name.or(Some("chevron-left")), false);
    }
    if let Some(rest) = label.strip_suffix('›') {
        return (rest.trim_end(), icon_name, true);
    }
    (label, icon_name, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, point, size};

    #[gpui::test]
    fn a_conflict_policy_picked_in_sync_status_is_the_one_sync_uses(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(ThemeTokens::default()));
        let state = cx.new(|_| AppState::open(None, true).expect("demo library"));
        state.update(cx, |st, _| st.open_dialog = Some(ActiveDialog::SyncStatus));
        let (overlay, vcx) = cx.add_window_view(|_, cx| OverlayHostView::new(state.clone(), cx));
        let view = overlay.clone();
        vcx.draw(point(px(0.), px(0.)), size(px(1200.), px(860.)), move |_, _| {
            view.into_element()
        });
        let pill = vcx
            .debug_bounds("sync-conflict-policy-local")
            .expect("the policy buttons are drawn");

        vcx.simulate_click(pill.center(), Modifiers::default());
        vcx.run_until_parked();

        assert_eq!(
            state.read_with(vcx, |st, _| st.zotero_sync_account().settings.conflicts),
            SyncConflictChoice::Local
        );
    }

    #[test]
    fn last_synced_is_relative_and_shows_no_time_while_syncing() {
        let at = "2026-12-01T10:00:00Z";
        let then = parse_date_ms(at);
        let after = |secs: i64| last_synced_label(false, Some(at), then + secs * 1_000);
        assert_eq!(after(-90), "Just now");
        assert_eq!(after(59), "Just now");
        assert_eq!(after(60), "1 minute ago");
        assert_eq!(after(5 * 60), "5 minutes ago");
        assert_eq!(after(3_600), "1 hour ago");
        assert_eq!(after(3 * 3_600), "3 hours ago");
        assert_eq!(after(2 * 86_400), "2 days ago");
        assert_eq!(after(7 * 86_400), "7 days ago");
        assert_eq!(after(8 * 86_400), "2026-12-01");
        assert_eq!(last_synced_label(true, Some(at), then), "Syncing now…");
        assert_eq!(
            last_synced_label(false, None, then),
            "Not yet synced this session"
        );
    }

    #[test]
    fn plugin_dialog_identity_and_mini_json_parse_tree() {
        let dlg = ActiveDialog::PluginDialog {
            plugin_id: "citations".into(),
            title: "Citation Summary".into(),
            subtitle: Some("Live overview".into()),
            tree_json: r#"{"rev":2,"root":{"type":"box","children":[{"type":"callout","tone":"info","title":"Ready","message":"42 citations found."}]}}"#.into(),
        };
        assert_eq!(
            dialog_identity_tag(&dlg),
            "plugin-dialog:citations:Citation Summary"
        );
        let ActiveDialog::PluginDialog { tree_json, .. } = dlg else {
            unreachable!();
        };
        let parsed = parse_mini_json(&tree_json).expect("valid plugin dialog tree JSON");
        let root = parsed.get("root").expect("root node");
        assert_eq!(root.get("type").and_then(MiniJson::as_str), Some("box"));
        let kids = root.get("children").and_then(MiniJson::as_array).expect("children");
        assert_eq!(kids.len(), 1);
        assert_eq!(
            kids[0].get("message").and_then(MiniJson::as_str),
            Some("42 citations found.")
        );
    }

    #[test]
    fn detect_import_format_from_path_matches_extensions() {
        assert_eq!(
            detect_import_format_from_path(Path::new("refs.bib"), "auto"),
            "bibtex"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("refs.ris"), "auto"),
            "ris"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("library.json"), "auto"),
            "csljson"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("zotero.sqlite"), "auto"),
            "sqlite"
        );
        assert_eq!(
            detect_import_format_from_path(
                Path::new("alice@www.mendeley.com.sqlite"),
                "auto"
            ),
            "mendeley"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("library.rdf"), "auto"),
            "rdf"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("pubmed.nbib"), "auto"),
            "pubmed-nbib"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("records.mods"), "auto"),
            "mods"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("library.xml"), "auto"),
            "auto"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("library.xml"), "endnote-xml"),
            "endnote-xml"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("library.xml"), "mods"),
            "mods"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("backup.sqlite"), "mendeley"),
            "mendeley"
        );
    }

    #[test]
    fn export_suggested_filename_matches_format() {
        assert_eq!(export_suggested_filename("bibtex"), "library.bib");
        assert_eq!(export_suggested_filename("betterbibtex"), "library.bib");
        assert_eq!(export_suggested_filename("ris"), "library.ris");
        assert_eq!(export_suggested_filename("csljson"), "library.json");
        assert_eq!(export_suggested_filename("csv"), "library.csv");
    }

    #[test]
    fn menu_row_presentation_uses_svg_chevrons_without_text_glyphs() {
        assert_eq!(
            menu_row_presentation("‹ Back", Some("chevron-left")),
            ("Back", Some("chevron-left"), false)
        );
        assert_eq!(
            menu_row_presentation("‹ Back", None),
            ("Back", Some("chevron-left"), false)
        );
        assert_eq!(
            menu_row_presentation("More ›", Some("ellipsis")),
            ("More", Some("ellipsis"), true)
        );
        assert_eq!(
            menu_row_presentation("Add Attachment ›", Some("paperclip")),
            ("Add Attachment", Some("paperclip"), true)
        );
        assert_eq!(
            menu_row_presentation("Attach File…", Some("paperclip")),
            ("Attach File…", Some("paperclip"), false)
        );
    }
}
