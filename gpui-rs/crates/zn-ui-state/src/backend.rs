use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicBool;
#[cfg(target_arch = "wasm32")]
use std::sync::atomic::{AtomicI64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(all(test, not(target_arch = "wasm32")))]
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{AsyncApp, ClipboardItem, Context, Pixels, Point, WeakEntity};
#[cfg(not(target_arch = "wasm32"))]
use gpui::Subscription;
use serde_json::{Map, Value, json};
#[cfg(target_arch = "wasm32")]
use zn_base::traits::Clock;
use zn_base::traits::SqlBackend;
use zn_cite_runtime::{
    CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, EnginePreviewOutput, ThreeEnginePreview,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::db::{
    attachments::get_attachment_with_base,
    collections::{
        Collection, CreateCollectionOptions, UpdateCollectionPatch, create_collection,
        delete_collection, list_collections, update_collection,
    },
    items::{
        ChildSummary, CreateItemOptions, DeletedItemChange, ItemDetail, ItemGroup, ItemSummary,
        ListOptions, create_item, get_item_detail, list_item_groups, list_items, patch_item,
        set_items_deleted as db_set_items_deleted,
    },
    libraries::{Library, USER_LIBRARY, library_of_item, list_libraries},
    tags::{TagColor, TagCount, add_tags, get_tag_colors, remove_tags, set_tag_colors},
};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::collections::list_collections_without_counts;
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::tags::list_tags;
#[cfg(not(target_arch = "wasm32"))]
use zn_search::searches::store::SystemClock;
use zn_search::{
    search::fts::{SearchHit, SearchOpts, search_items},
    searches::{
        store::{
            create_saved_search, delete_saved_search, list_saved_searches, update_saved_search,
        },
        types::MatchMode,
    },
};
use zn_services::connector_server::{FnPluginMcpBridge, PluginMcpBridge, PluginMcpToolSpec};
use zn_services::{
    ConflictResolution, FullTextJobProgress, OAuthCallbackHandle, OAuthCallbackPayload,
    ServiceEvent, ServicesManager, SyncConflict,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_theme::telemetry::{TraceSpan, trace_mark};
use zn_ui_theme::tokens::{
    BasePalette, CardSurfaceStyle, ColorSchemeId, ContrastLevel, CornerStyle, CustomThemeOverrides,
    FontChoice, ItemHeaderStyle, JournalColorStyle, SectionHeaderStyle, ThemeAppearance, ThemeMode,
    ThemeTokens, TitleFontChoice, default_custom_journal,
};
use zn_wasm_runtime::{
    ContributionKind, PluginHostContext, PluginHostRuntime, PluginUiAction, PluginUiTree,
    TranslatorCatalog,
};

use crate::collection_style::{
    CollectionGroupKey, CollectionSortKey, CollectionStyleStore, collection_style_path,
    palette_name,
};
use crate::demo::seed_demo_library;
use crate::item_sections::{ItemSection, SectionDestination, merge_section_order};
use crate::shortcuts::{Chord, CommandDef, ShortcutError, ShortcutRegistry};
use crate::types::*;

mod cite_jobs;
mod filter_query;
pub use filter_query::FILTER_QUERY_DEBOUNCE;
pub mod semantic_search;
pub use semantic_search::SemanticRuntimeState;
#[cfg(not(target_arch = "wasm32"))]
mod export_full;
#[cfg(not(target_arch = "wasm32"))]
pub use export_full::{ExportFullRequest, ExportFullResult, ExportScope};
pub mod style_preview;
pub mod universal_cite;
pub use universal_cite::{
    RichClipboardReader, RichClipboardWriter, SystemPasteFn, UNIVERSAL_CITE_DIALOG_KIND,
    UNIVERSAL_CITE_DIALOG_PREFIX,
};
pub use cite_jobs::{
    CitationCopy, CitePreviewRequest, CitePreviewResult, CitePreviewSample, compute_cite_preview,
    compute_cite_preview_items, format_quote_with_citation, runtime_engine, sample_preview_item,
    sample_preview_items,
};
use cite_jobs::is_cite_section;
mod add_identifier;
pub(crate) mod add_items_full;
mod bulk_edit;
mod tag_visibility;
pub(crate) mod attachment_files;
#[cfg(not(target_arch = "wasm32"))]
mod drop_files;
mod fulltext_index;
mod fulltext_attach;
#[cfg(not(target_arch = "wasm32"))]
pub mod plugin_host_ui;
#[cfg(not(target_arch = "wasm32"))]
mod plugins_permissions;
pub mod item_fields;
mod import_full;
#[cfg(not(target_arch = "wasm32"))]
pub use fulltext_attach::FullTextPdfFinder;
mod pdf_metadata;
pub use pdf_metadata::MetadataHttpHook;
#[cfg(target_arch = "wasm32")]
pub use add_identifier::register_web_add_by_identifier_hook;
#[cfg(target_arch = "wasm32")]
pub use pdf_metadata::{register_web_retrieve_metadata_from_child_hook, register_web_retrieve_metadata_hook};
mod reference_updates;
pub use reference_updates::{ReferenceUpdateEntry, ReferenceUpdateSession};

#[cfg(not(target_arch = "wasm32"))]
mod plugin_events;
#[cfg(not(target_arch = "wasm32"))]
pub use plugin_events::{
    PLUGIN_EVENT_PUMP_BUSY_MS, PLUGIN_EVENT_PUMP_IDLE_MS, PLUGIN_TIMER_DEADLINE_MS,
};
#[cfg(not(target_arch = "wasm32"))]
pub use zn_wasm_runtime::{EventOutcome, PluginEventReport};
mod proxies;
pub(crate) mod trash_files;
pub mod menus_extra;
mod read_state;
pub use read_state::parse_date_ms;
pub mod sync_account;
mod reader_annotations;
mod duplicates_merge;
pub use duplicates_merge::{
    DuplicateMergeField, DuplicateMergeItem, DuplicateMergeSession, DuplicateMergeUnion,
    DuplicateMergeValue, core_error_message, field_label, open_duplicate_merge_session,
    value_text,
};
mod prefs_apply;
mod web_sync;
pub use web_sync::{
    WebSyncError, WebSyncErrorKind, WebSyncHttpHook, WebSyncPhase, WebSyncProgress,
    WebSyncTracker,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod zotero_local_sync;
pub mod bbt_app;
pub mod live_bib_app;
pub mod saved_search_full;
#[cfg(not(target_arch = "wasm32"))]
pub mod library_backup;
#[cfg(not(target_arch = "wasm32"))]
pub mod maintenance_extra;
pub mod first_run;
pub mod watched_folders;
pub use watched_folders::{
    WATCHED_ACTIVITY_LIMIT, WatchedImportActivity, WatchedImportStatus, abbreviate_folder_path,
};
pub mod whats_new;
pub use whats_new::{
    MAX_RECENT_RELEASES, ReleaseNoteGroup, ReleaseNoteItem, ReleaseNotesEntry,
    current_installed_release_version, normalize_release_version, parse_changelog_releases,
    recent_release_notes, should_show_whats_new_after_update,
};

/// Most PDF thumbnail pre-warms waiting for the item list (the list drains them on its next update).
const MAX_PENDING_THUMB_PREWARMS: usize = 64;

/// Maximum number of recently used collections retained in MRU order.
pub const MAX_RECENT_COLLECTIONS: usize = 5;

#[cfg(target_arch = "wasm32")]
static WASM_CLOCK_SEQ: AtomicI64 = AtomicI64::new(1);

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Clone, Copy, Default)]
struct SystemClock;

#[cfg(target_arch = "wasm32")]
impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        WASM_CLOCK_SEQ.fetch_add(1, Ordering::Relaxed)
    }

    fn now_iso(&self) -> String {
        zn_ops::maintenance::format_iso_utc(self.now_ms())
    }
}

#[cfg(target_arch = "wasm32")]
struct TraceSpan;

#[cfg(target_arch = "wasm32")]
impl TraceSpan {
    fn start(_phase: &'static str, _detail: impl Into<String>) -> Self {
        Self
    }

    fn with_slow_warn(self, _threshold: Duration) -> Self {
        self
    }
}

#[cfg(target_arch = "wasm32")]
fn trace_mark(_phase: &'static str, _detail: &str) {}

pub struct AppState {
    db: Box<dyn SqlBackend>,
    pub db_path: String,
    fast_boot: bool,
    #[cfg(not(target_arch = "wasm32"))]
    fulltext_index_progress: Option<Arc<fulltext_index::IndexProgress>>,
    #[cfg(not(target_arch = "wasm32"))]
    fulltext_missing_scan_in_flight: Arc<AtomicBool>,
    pub attachments_base_dir: Option<String>,
    pub is_demo: bool,
    cite_runtime: Arc<CiteRuntime>,
    translators: TranslatorCatalog,
    plugin_host: Arc<Mutex<PluginHostRuntime>>,
    /// The plugin list could not be read because a plugin was running; try again.
    plugins_ui_stale: bool,
    /// The item pane sections of plugins have to be rendered again.
    plugin_sections_stale: bool,
    /// A background render of those sections is running.
    plugin_sections_rendering: bool,
    services: ServicesManager,

    // Tabs & layout
    pub active_tab: ActiveTab,
    pub reader_tabs: Vec<ReaderTabInfo>,
    pub note_tabs: Vec<NoteTabInfo>,
    pub new_tabs: Vec<String>,
    next_new_tab_seq: u64,
    pub tab_strip_order: Vec<ActiveTab>,
    pub tab_split: Option<TabSplitState>,
    #[cfg(not(target_arch = "wasm32"))]
    institutional_pdf: fulltext_attach::InstitutionalPdfState,
    pub settings_open: bool,
    pub left_open: bool,
    pub right_open: bool,
    pub show_menubar: bool,
    /// User preference for themed custom window title bar (`Settings > General > Window`).
    pub custom_titlebar: bool,
    /// Whether the currently open native desktop window was created with custom title bar chrome
    /// (prevents double or missing title bars on Windows/macOS before restart, and updates live on Linux).
    pub active_custom_titlebar: bool,
    /// Optional platform chrome override used by headless `zn-ui-tests` to verify Windows, macOS,
    /// and Linux top-bar layouts on any host OS.
    pub top_chrome_override: Option<zn_ui_theme::TopChromePlatform>,
    pub sidebar_width: f32,
    pub itempane_width: f32,
    pub itempane_header_mode: ItemPaneHeaderMode,
    pub collections_fraction: f32,
    pub library_section_open: bool,
    pub collections_section_open: bool,
    pub tags_section_open: bool,
    pub show_auto_tags: bool,
    /// Rubber-band stretch past the ends of scrolling lists (Settings > Appearance).
    pub elastic_scrolling: bool,

    // Library / sidebar data
    pub libraries: Vec<Library>,
    pub library_id: i64,
    pub view: LibraryView,
    pub collections: Vec<Collection>,
    /// Recently selected, added-to, or dropped-on collection keys (MRU at index 0, max 5).
    pub recent_collection_keys: Vec<String>,
    pub expanded_collections: HashSet<String>,
    pub collection_styles: CollectionStyleStore,
    pub saved_searches: Vec<SavedSearchInfo>,
    pub saved_search_defs: Vec<SavedSearchDef>,
    pub tags: Vec<TagCount>,
    /// Tags whose every use is automatic (added by an importer or translator); hidden from the
    /// tag selector while "Display Automatic" is off, unless they have a colour.
    pub auto_only_tags: HashSet<String>,
    pub tags_loaded: bool,
    pub tags_loading: bool,
    tags_library_id: Option<i64>,
    #[cfg(not(target_arch = "wasm32"))]
    bg_tags_rx: Option<mpsc::Receiver<(i64, Vec<TagCount>, HashSet<String>)>>,
    pub tag_colors: HashMap<String, TagColor>,
    pub tag_filter: Vec<String>,
    pub tag_search_query: String,
    pub duplicate_count: i64,

    // List query & display state
    pub filter_query: String,
    /// Active ad-hoc advanced search filter (applied without saving to the sidebar).
    pub active_advanced_search: Option<ActiveAdvancedSearch>,
    /// Active nested boolean condition-tree advanced search (sibling to `active_advanced_search`).
    pub active_advanced_search_tree: Option<zn_search::searches::types::ConditionGroup>,
    /// Target entity level for `active_advanced_search_tree`.
    pub active_advanced_search_level: zn_search::searches::types::SearchResultLevel,
    /// Whether the next `ActiveDialog::SavedSearchBuilder` open should show the Save / Name box.
    pub saved_search_prompt_save: bool,
    /// `true` from a keystroke in the search box until its results are on screen.
    pub search_pending: bool,
    search_generation: u64,
    /// When `true`, the next finished list query selects the first returned row (view/library switch).
    select_first_after_query: bool,
    /// Searches the typing path has started (tests: several quick keystrokes must run one).
    #[doc(hidden)]
    pub filter_query_runs: u32,
    pub qmode: QuickSearchMode,
    pub view_mode: ViewMode,
    pub card_density: CardDensity,
    pub card_tile_mode: CardTileMode,
    pub card_fetch_site_icons: bool,
    pub show_card_tags: bool,
    pub show_card_star: bool,
    pub show_card_icons: bool,
    pub show_card_abstract: bool,
    pub show_card_venue: bool,
    pub show_card_doi: bool,
    pub show_card_citekey: bool,
    pub show_card_actions: bool,
    pub show_card_action_primary: bool,
    pub show_card_action_webpage: bool,
    pub show_card_action_cite: bool,
    pub show_card_action_quick_copy: bool,
    pub show_list_checkboxes: bool,
    pub show_unread_dots: bool,
    pub group_by: GroupBy,
    pub sort_levels: Vec<SortLevel>,
    pub collapsed_groups: HashSet<String>,
    pub visible_columns: Vec<String>,
    pub column_widths: HashMap<String, f32>,
    pub pending_table_column_action: Option<TableColumnAction>,
    pub pending_reader_jump: Option<(String, usize, Option<String>)>,

    // Items & selection
    pub items: Vec<ItemSummary>,
    /// Raised whenever the rows of the item list change: `items`, `groups`, `total_items`,
    /// `group_by`, `collapsed_groups`, `expanded_items` or `item_children`. The list caches its
    /// rows and row heights under [`AppState::list_rows_revision`], so selection, detail, toast
    /// and sync updates never rebuild them.
    pub items_revision: u64,
    pub total_items: i64,
    pub groups: Vec<ItemGroup>,
    pub fulltext_hits: Vec<SearchHit>,
    pub fulltext_total: i64,
    pub semantic: SemanticRuntimeState,
    pub hybrid_search_hits: Vec<zn_search::semantic::store::HybridSearchHit>,
    pub selected_keys: Vec<String>,
    selection_set_cache: RefCell<SelectionSetCache>,
    pub primary_selected: Option<String>,
    pub focus_index: usize,
    pub expanded_items: HashSet<String>,
    pub item_children: HashMap<String, Vec<ChildSummary>>,
    pub selected_detail: Option<ItemDetail>,
    pub read_keys: HashSet<String>,
    read_state_path: Option<PathBuf>,
    /// Items marked unread, the read-state install time and the file's on/off switch.
    read_meta: read_state::ReadMeta,
    /// Item menu extras: the Locate engines and the hooks the tests use.
    pub extra: menus_extra::ExtraState,

    // Item pane UI state
    pub active_itempane_section: String,
    pub collapsed_itempane_sections: HashSet<String>,
    /// Order of the item pane's movable sections, top to bottom (all sections, saved with prefs).
    pub item_section_order: Vec<ItemSection>,
    /// Which entries the item right-click menu shows at the top level, and their order (saved with prefs).
    pub item_menu: crate::item_menu::ItemMenuLayout,
    /// Sections the window layout shows in panels of their own (kept in step by the app).
    pub detached_sections: Vec<ItemSection>,
    /// True while the window layout is being customised (kept in step by the app).
    pub layout_editing: bool,
    /// The section being dragged right now, so the window layout can show its drop zones.
    pub dragging_section: Option<ItemSection>,
    /// Sections the item pane asked to move into the window layout (handled by the app).
    pub pending_section_moves: Vec<(ItemSection, SectionDestination)>,
    pub editing_note_key: Option<String>,
    pub editing_field: Option<String>,
    /// An item whose title the item pane should open for editing as soon as it shows that item (set after Duplicate
    /// Item and Create Parent Item, so the new item can be named right away). The pane clears it.
    pub pending_title_edit: Option<String>,
    /// An item whose attach form (`true`: a local file, `false`: a web address) the item pane should open as soon as
    /// it shows that item ("Add Attachment" in the item menu). The pane clears it.
    pub pending_attach_form: Option<(String, bool)>,
    /// An item and section id (for example, `"notes"`) the item pane should scroll to as soon as
    /// it shows that item. The pane clears it.
    pub pending_section_jump: Option<(String, String)>,

    // Settings state
    pub settings_section: String,
    pub settings_query: String,
    pub theme_mode: ThemeMode,
    pub color_scheme: ColorSchemeId,
    pub custom_accent: String,
    pub font_choice: FontChoice,
    pub base_font_size: f32,
    pub title_font: TitleFontChoice,
    pub card_surface: CardSurfaceStyle,
    pub section_header: SectionHeaderStyle,
    pub base_palette: BasePalette,
    pub contrast_level: ContrastLevel,
    pub corner_style: CornerStyle,
    pub item_header_style: ItemHeaderStyle,
    pub journal_color_style: JournalColorStyle,
    pub custom_journal: String,
    pub custom_theme: Option<CustomThemeOverrides>,
    pub cite_engine: CiteEngine,
    /// Zotero's "Include URLs of paper articles in references" (off by default).
    pub cite_paper_article_urls: bool,
    pub cite_style: String,
    pub citeproc_js_installing: bool,
    pub citeproc_js_error: Option<String>,
    /// Universal Floating Citation Picker ("SmartCite Anywhere") settings & state.
    pub universal_picker_hotkey_enabled: bool,
    pub universal_picker_hotkey: String,
    pub universal_picker_default_format: zn_cite_runtime::UniversalCiteFormat,
    pub universal_picker_last_format: Option<zn_cite_runtime::UniversalCiteFormat>,
    pub universal_picker_latex_command: String,
    pub universal_picker_pinned: bool,
    pub universal_picker_edge_tab_enabled: bool,
    pub edge_cite_sidebar_open: bool,
    pub edge_cite_sidebar_width: f32,
    pub edge_cite_sidebar_focus_on_open: bool,
    pub universal_hotkey_status: String,
    universal_picker_seq: u64,
    rich_clipboard_writer: Option<RichClipboardWriter>,
    rich_clipboard_reader: Option<RichClipboardReader>,
    system_paste_fn: Option<SystemPasteFn>,
    pub doc_watch: zn_services::DocWatchManager,
    #[cfg(not(target_arch = "wasm32"))]
    doc_watch_last_poll: Option<std::time::Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    doc_watch_in_flight: std::collections::HashSet<std::path::PathBuf>,
    pub reader_default_zoom: String,
    pub reader_appearance: String,
    pub reader_scroll_mode: String,
    pub reader_spread_mode: String,
    pub reader_open_reading_view: bool,
    /// Render PDF vector paths and text on the GPU when available (`Settings > Reader`).
    pub pdf_gpu_rendering: bool,
    /// Settings > Read Aloud, with API keys loaded from the keychain.
    pub read_aloud: crate::read_aloud::ReadAloudPrefs,
    /// Goes up whenever `read_aloud` changes, so an open reader knows to re-read it.
    pub read_aloud_seq: u64,
    /// Voices from the computer and the providers that are set up.
    pub read_aloud_voices: crate::read_aloud::VoiceCatalogue,
    /// Experimental pref: edit notes with the built-in rich editor instead of Markdown source.
    pub native_note_editor: bool,
    /// The main window's last frame, as loaded from preferences and updated by the desktop app
    /// while the window moves. Written back with the other preferences.
    pub window_frame: Option<crate::window_frame::SavedWindowFrame>,
    /// Keyboard shortcuts in force (defaults plus the person's changes).
    pub shortcuts: ShortcutRegistry,
    /// Goes up whenever `shortcuts` changes, so the app knows to rebuild its key bindings.
    pub shortcuts_revision: u64,
    pub auto_attach_pdfs: bool,
    pub auto_tag: bool,
    pub prefer_site_translators: bool,
    pub auto_download_zotero_translators: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) translator_hint_shown: bool,
    pub translator_sync_busy: bool,
    pub translator_sync_error: Option<String>,
    pub openurl_resolver: String,
    pub fulltext_settings: zn_services::fulltext_sources::FullTextSettings,
    pub sync_status: SyncState,
    pub sync_conflicts: Vec<SyncConflict>,
    pub web_sync: WebSyncTracker,
    pub fulltext_progress: FullTextJobProgress,
    pub pdf_metadata_progress: PdfMetadataProgress,
    add_identifier_progress: Option<(usize, usize)>,
    pub oauth_callback_url: Option<String>,
    pub oauth_last_payload: Option<OAuthCallbackPayload>,
    oauth_listener: Option<OAuthCallbackHandle>,
    pub plugins: PluginUiRegistry,
    pub service_status: ServiceStatus,
    /// Last probed Microsoft Word add-in & Browser connector installation status.
    pub integrations_status: zn_services::IntegrationsStatus,
    /// True once at least one background `integrations_status()` probe has finished.
    pub integrations_loaded: bool,
    /// In-flight connector install/uninstall target (`"word"` or `"chrome"`).
    pub integrations_busy: Option<String>,
    /// Active startup reminder banner when Word add-in and/or Browser connector is not installed.
    pub connector_setup_notice: Option<zn_services::ConnectorSetupNotice>,
    /// Ensures the automatic startup connector probe runs at most once per session.
    connector_probe_started: bool,
    /// Set when a word processor requests an interactive dialog so the desktop window raises itself.
    pub pending_window_activate: bool,
    /// Set by an "Open in Zinc" reveal so the main library window comes to the front.
    /// Kept apart from `pending_window_activate`: a word-processor dialog has its own floating
    /// window and must leave the main library window behind.
    pending_reveal_activate: bool,
    /// Item the list scrolls to and focuses on its next render (set by a successful reveal).
    pending_scroll_to_item: Option<String>,
    /// A reveal (item key, attachment to open) that arrived before the library had loaded the
    /// item; retried by `replay_pending_reveal` once the list has loaded.
    pending_reveal_after_load: Option<(String, Option<String>)>,
    /// PDF attachments just added; the item list renders their card thumbnails even when off-screen.
    pending_thumb_prewarms: Vec<String>,
    /// Dialog ID currently being relayed from a `--serve` daemon still finishing an active
    /// word-processor transaction on the preferred API port.
    remote_daemon_dialog_id: Option<String>,
    #[cfg(not(target_arch = "wasm32"))]
    remote_daemon_poll_in_flight: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    remote_daemon_next_poll_at: Option<std::time::Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    remote_daemon_backoff_ms: u64,
    pub duplicate_groups: Vec<DuplicateGroupUi>,
    /// True while background duplicate detection is running.
    pub duplicates_loading: bool,
    /// The set loaded in the Duplicate Merge pane (master, differing fields, choices).
    pub duplicate_merge: Option<DuplicateMergeSession>,
    /// Active "Find Reference Updates" review session (single or batch).
    pub reference_updates: Option<ReferenceUpdateSession>,
    reference_updates_generation: u64,
    duplicates_loaded: bool,
    duplicates_library_id: Option<i64>,
    duplicates_generation: u64,
    boot_generation: u64,
    #[cfg(target_arch = "wasm32")]
    wasm_hydration_gen: u64,
    pub import_in_progress: bool,
    pub export_in_progress: bool,
    #[cfg(not(target_arch = "wasm32"))]
    reload_generation: u64,
    #[cfg(not(target_arch = "wasm32"))]
    bg_hydrate_rx: Option<mpsc::Receiver<BgHydrateMsg>>,
    /// Tells the running background load to stop (set when the view changes under it).
    #[cfg(not(target_arch = "wasm32"))]
    bg_hydrate_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Number of background pages applied since the last view change (tests and diagnostics).
    #[doc(hidden)]
    pub bg_hydrate_batches: u32,
    /// Replaces the operating system's "open with default app" step (tests only).
    #[doc(hidden)]
    pub external_open_hook: Option<ExternalOpenHook>,
    /// Replaces outbound HTTP requests for metadata retrieval (tests only).
    #[doc(hidden)]
    pub metadata_http_hook: Option<MetadataHttpHook>,
    /// Replaces the PDF URL lookup while keeping the real download (tests only).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fulltext_pdf_finder: Option<FullTextPdfFinder>,
    proxy_config: zn_services::proxies::ProxyConfig,
    #[cfg(not(target_arch = "wasm32"))]
    bg_services_rx: Option<mpsc::Receiver<BgServicesReady>>,
    /// Citation warm-up: `None` until the launch warm-up, then the style last warmed (`Some("")`
    /// when nothing was warmed, e.g. with Hayagriva selected).
    #[cfg(not(target_arch = "wasm32"))]
    cite_prewarmed_style: Option<String>,
    pub cite_preview_text: String,
    pub cite_preview_citation: String,
    pub cite_preview_comparison: Option<ThreeEnginePreview>,
    pub cite_preview_compare_all: bool,
    /// Reference type (or selected library item) formatted in Settings > Citations previews.
    pub cite_preview_sample: CitePreviewSample,
    /// Output of the chosen engine for the last finished preview.
    pub cite_preview_active: Option<EnginePreviewOutput>,
    /// A preview is being formatted in the background.
    pub cite_preview_pending: bool,
    cite_preview_generation: u64,
    /// Settings and item of the newest preview (finished or still running).
    cite_preview_request: Option<CitePreviewRequest>,
    /// Settings > Citations: the style picked in the list for previewing beside it.
    pub style_preview: style_preview::StylePreviewState,
    pub pending_drag_out: Option<(String, String)>,

    // Overlays
    pub open_menu: Option<OpenMenu>,
    pub open_dialog: Option<ActiveDialog>,
    /// Toasts still on screen, oldest first; the overlay draws `visible_toasts`.
    pub toasts: Vec<ToastMessage>,
    /// Notification history, newest first, capped at `TOAST_HISTORY_LIMIT`.
    pub notifications: Vec<NotificationEntry>,
    /// Notifications added since the tray last opened; the bell's unread badge.
    pub unread_notifications: usize,
    pub notification_tray_open: bool,
    /// Pending action triggered from an update notification button (consumed by `SettingsView`).
    pub pending_update_action: Option<PendingUpdateNotificationAction>,
    /// Update version ignored for the current session so quiet checks do not re-notify.
    pub ignored_update_version: Option<String>,
    next_toast_id: u64,
    next_toast_hide_token: u64,
    export_collection_key: Option<String>,
    /// Keeps the plugin lifecycle subscriptions (`app-shutdown`) alive.
    #[cfg(not(target_arch = "wasm32"))]
    plugin_lifecycle_subs: Vec<Subscription>,
    /// Better BibTeX: key upkeep, automatic export schedule and window hints (`backend/bbt_app.rs`).
    bbt: bbt_app::BbtAppState,
    /// Standalone `.bib` live-sync session and bidirectional auto-export poll (`backend/live_bib_app.rs`).
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "standalone .bib file mode is native-only")
    )]
    live_bib: live_bib_app::LiveBibAppState,
    /// Syncing with the Zotero desktop app's library on this computer (`backend/zotero_local_sync.rs`).
    #[cfg(not(target_arch = "wasm32"))]
    zotero_local: zotero_local_sync::LocalSyncUi,
    /// The zotero.org account this library is linked to, and the sync settings saved beside it.
    zotero_sync: sync_account::ZoteroSyncAccountState,
    /// Whether the operating system is using a dark appearance. Decides the look when the theme
    /// mode is "System"; the window sets it at start and when the system setting changes.
    pub system_dark: bool,
    /// Persisted Watched Folders configuration (master switch + per-folder rules).
    pub watched_folders: zn_services::WatchedFoldersSettings,
    /// In-memory watched-folder import queue and recent activity log.
    watched_folders_rt: watched_folders::WatchedFoldersRuntime,
    /// Last installed Zinc release version seen by the user (for post-update What's New modal).
    pub last_seen_version: Option<String>,
    /// Whether an existing `prefs.json` was loaded when this `AppState` started.
    pub had_existing_prefs_on_load: bool,
    /// Pending confirmation before launching a non-executable external attachment from a group library.
    pub pending_group_attachment_confirm: Option<PendingExternalAttachment>,
    /// Active storage-quota error message (e.g. HTTP 413 during sync) for banner rendering.
    pub storage_quota_exceeded: Option<String>,
    /// Nothing in any library may be changed (the extension's library tab sets this).
    pub library_read_only: bool,
    /// Why, in words for people. Shown when a change is refused.
    pub library_read_only_reason: Option<String>,
    /// `prefs.json` exists but could neither be read nor moved aside: saving would destroy it.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "the browser edition keeps no preferences file")
    )]
    prefs_save_blocked: bool,
    /// Writes queued preference and read-mark files before the process ends.
    #[cfg(not(target_arch = "wasm32"))]
    quit_flush: Option<Subscription>,
    /// Global bounded Undo / Redo history for library mutations.
    pub undo_stack: crate::undo::UndoStack,
    /// Raised when undo or redo changes stored reader annotations: an open reader that sees a
    /// new value reads its annotations again.
    pub annotations_revision: u64,
    /// Active reader page labels keyed by parent `item_key` (for citation helpers).
    pub reader_tab_page_labels: HashMap<String, String>,
    /// Pinned tabs sorted to the front of the tab strip and protected from Ctrl+W.
    pub pinned_tabs: HashSet<ActiveTab>,
    /// Closed tabs retained for reopen (`Ctrl+Shift+T`), oldest first, capped at 25.
    pub closed_tab_history: Vec<ClosedTabEntry>,
    /// Whether the quick Tabs Switcher popup (`Ctrl+;`) is open.
    pub tabs_switcher_open: bool,
    /// Set by `request_new_window` (`Ctrl+N`); consumed by the desktop window shell.
    pub pending_new_window_request: bool,
    /// Additional library tabs beyond the primary `ActiveTab::Library`.
    pub extra_library_tabs: Vec<LibraryTabInfo>,
    /// Currently active extra library tab id (`None` = primary `ActiveTab::Library`).
    pub active_library_tab_id: Option<String>,
    next_library_tab_seq: u64,
    /// Multi-collection / multi-library union selection (`len >= 2` activates union queries).
    pub selected_views: Vec<(i64, LibraryView)>,
    /// Dynamic plugin blocklist enforcing hard/soft blocks on install and enable.
    pub plugin_blocklist: zn_plugin_sup::PluginBlocklist,
}

/// Stand-in for opening a file with the operating system's default app (tests only).
pub type ExternalOpenHook = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

/// Self-validating O(1) lookup cache for `AppState::selected_keys`.
///
/// External UI crates and tests mutate `pub selected_keys: Vec<String>` directly; recording
/// the backing slice pointer, length, and boundary samples guarantees the cached `HashSet`
/// automatically rebuilds whenever `selected_keys` is reassigned or modified externally.
#[derive(Default)]
struct SelectionSetCache {
    ptr: usize,
    len: usize,
    first: Option<String>,
    mid: Option<String>,
    last: Option<String>,
    keys: HashSet<String>,
}

impl SelectionSetCache {
    fn matches(&self, selected: &[String]) -> bool {
        let len = selected.len();
        if self.len != len || self.ptr != selected.as_ptr() as usize {
            return false;
        }
        if len == 0 {
            return true;
        }
        self.first.as_deref() == Some(selected[0].as_str())
            && self.last.as_deref() == Some(selected[len - 1].as_str())
            && self.mid.as_deref() == Some(selected[len / 2].as_str())
    }

    fn rebuild(&mut self, selected: &[String]) {
        self.ptr = selected.as_ptr() as usize;
        self.len = selected.len();
        if selected.is_empty() {
            self.first = None;
            self.mid = None;
            self.last = None;
            self.keys.clear();
        } else {
            self.first = Some(selected[0].clone());
            self.mid = Some(selected[selected.len() / 2].clone());
            self.last = Some(selected[selected.len() - 1].clone());
            self.keys.clear();
            self.keys.reserve(selected.len());
            for k in selected {
                self.keys.insert(k.clone());
            }
        }
    }

    fn invalidate(&mut self) {
        self.ptr = 0;
        self.len = usize::MAX;
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct AtomicBoolResetGuard(Arc<AtomicBool>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for AtomicBoolResetGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Coalesced atomic background JSON writer for `prefs.json` and `read-state.json`.
///
/// Desktop users get zero UI-thread file I/O on rapid toggles and arrow-key navigation, while
/// unit tests and `EnvIsolationGuard`-isolated UI tests persist synchronously for deterministic
/// reload assertions. Dropping `AppState` flushes any queued writes cleanly before shutdown.
#[cfg(not(target_arch = "wasm32"))]
mod bg_persist {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const COALESCE_DELAY: Duration = Duration::from_millis(120);

    struct State {
        pending: HashMap<PathBuf, String>,
        deadline: Option<Instant>,
        flush_requested: bool,
        writing: bool,
    }

    struct Writer {
        state: Mutex<State>,
        cv: Condvar,
    }

    static WRITER: OnceLock<Arc<Writer>> = OnceLock::new();

    pub(super) fn should_persist_sync() -> bool {
        cfg!(test)
            || std::env::var_os("ZN_CONFIG_DIR").is_some_and(|v| !v.is_empty())
            || std::env::var_os("ZN_READ_STATE").is_some_and(|v| !v.is_empty())
            || std::env::var_os("ZN_SYNC_PERSIST_TEST").is_some_and(|v| !v.is_empty())
    }

    pub(super) fn write_file_atomic(path: &Path, content: &str) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let temp = path.with_file_name(format!(
            "{}.{}.{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("zinc.json"),
            std::process::id(),
            nanos
        ));
        std::fs::write(&temp, content)?;
        if let Err(err) = std::fs::rename(&temp, path) {
            let _ = std::fs::remove_file(&temp);
            if std::fs::write(path, content).is_err() {
                return Err(err);
            }
        }
        Ok(())
    }

    fn writer() -> &'static Arc<Writer> {
        WRITER.get_or_init(|| {
            let w = Arc::new(Writer {
                state: Mutex::new(State {
                    pending: HashMap::new(),
                    deadline: None,
                    flush_requested: false,
                    writing: false,
                }),
                cv: Condvar::new(),
            });
            let bg = Arc::clone(&w);
            let _ = std::thread::Builder::new()
                .name("zn-bg-persist".into())
                .spawn(move || loop {
                    let batch: HashMap<PathBuf, String> = {
                        let mut st = bg.state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if st.pending.is_empty() {
                                st.flush_requested = false;
                                st.deadline = None;
                                bg.cv.notify_all();
                                st = bg.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                                continue;
                            }
                            if st.flush_requested {
                                break;
                            }
                            let now = Instant::now();
                            let deadline = st.deadline.unwrap_or(now);
                            if now >= deadline {
                                break;
                            }
                            let wait = deadline.saturating_duration_since(now);
                            let (guard, _) = bg
                                .cv
                                .wait_timeout(st, wait)
                                .unwrap_or_else(|e| e.into_inner());
                            st = guard;
                        }
                        st.deadline = None;
                        st.writing = true;
                        std::mem::take(&mut st.pending)
                    };
                    for (path, content) in batch {
                        let _ = write_file_atomic(&path, &content);
                    }
                    let mut st = bg.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.writing = false;
                    if st.pending.is_empty() {
                        st.flush_requested = false;
                        bg.cv.notify_all();
                    }
                });
            w
        })
    }

    pub(super) fn enqueue(path: PathBuf, content: String) {
        let w = writer();
        let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending.insert(path, content);
        st.deadline = Some(Instant::now() + COALESCE_DELAY);
        w.cv.notify_all();
    }

    pub(super) fn flush() {
        let Some(w) = WRITER.get() else {
            return;
        };
        let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.pending.is_empty() && !st.writing {
            return;
        }
        st.flush_requested = true;
        w.cv.notify_all();
        let timeout = Instant::now() + Duration::from_secs(2);
        while !st.pending.is_empty() || st.writing {
            let rem = timeout.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (guard, _) = w
                .cv
                .wait_timeout(st, rem)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for AppState {
    fn drop(&mut self) {
        self.cancel_background_hydration();
        bg_persist::flush();
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum BgHydrateMsg {
    /// Full collection list with exact per-collection item counts hydrated off the UI thread.
    Collections {
        library_id: i64,
        boot_gen: u64,
        collections: Vec<Collection>,
    },
    /// Exact group buckets of the view, sent first so group headers show correct counts while
    /// the rows are still arriving.
    Groups {
        library_id: i64,
        boot_gen: u64,
        groups: Vec<ItemGroup>,
    },
    /// One page of rows of the view, starting at row `offset`.
    Page {
        library_id: i64,
        boot_gen: u64,
        offset: usize,
        items: Vec<ItemSummary>,
        total: i64,
    },
}

#[cfg(not(target_arch = "wasm32"))]
struct BgServicesReady {
    plugin_host: Arc<Mutex<PluginHostRuntime>>,
    services: ServicesManager,
}

/// What reading the preferences at start-up gave.
struct LoadedPrefs {
    prefs: PersistedPrefs,
    /// A preferences file is there, usable or not.
    existed: bool,
    problem: Option<PrefsProblem>,
}

/// Why the preferences file could not be used.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug, PartialEq)]
enum PrefsProblem {
    /// It did not parse, and was renamed to this path so nothing in it is lost.
    MovedAside(PathBuf),
    /// It could not be read or renamed: it must not be overwritten.
    Unreadable,
}

fn build_plugin_host_context(
    db_path: &str,
    is_demo: bool,
    attachments_base_dir: Option<&str>,
    cite_runtime: Arc<CiteRuntime>,
) -> PluginHostContext {
    let db_opt = if is_demo || db_path.trim().is_empty() || db_path == ":memory:" {
        None
    } else {
        Some(PathBuf::from(db_path))
    };
    let att_opt = attachments_base_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    PluginHostContext::new(db_opt, cite_runtime, att_opt, None)
}

fn has_suffix_ignore_case(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.as_bytes()[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

/// The child attachment a reveal opens when no primary attachment is known: a PDF first, then
/// an EPUB, then a saved web page (by content type, else by file name).
fn readable_child_attachment(children: &[ChildSummary]) -> Option<&ChildSummary> {
    let rank = |c: &ChildSummary| -> Option<u8> {
        let ct = c.content_type.as_deref().unwrap_or_default();
        let name = c.title.as_str();
        if ct.contains("pdf") || has_suffix_ignore_case(name, ".pdf") {
            Some(0)
        } else if crate::attachment_kind::plugin_document_format(ct, Some(name)).is_some() {
            // A file type an installed extension opens in the reader (DjVu, ...).
            Some(1)
        } else if ct.contains("epub") || has_suffix_ignore_case(name, ".epub") {
            Some(2)
        } else if ct.contains("html")
            || has_suffix_ignore_case(name, ".html")
            || has_suffix_ignore_case(name, ".htm")
        {
            Some(3)
        } else {
            None
        }
    };
    children
        .iter()
        .filter(|c| c.item_type == "attachment")
        .filter_map(|c| rank(c).map(|r| (r, c)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, c)| c)
}

fn make_plugin_mcp_bridge(host: Arc<Mutex<PluginHostRuntime>>) -> Arc<dyn PluginMcpBridge> {
    let list_host = Arc::clone(&host);
    let call_host = host;
    Arc::new(FnPluginMcpBridge::new(
        move || {
            let Ok(ph) = list_host.lock() else {
                return Vec::new();
            };
            ph.list_exposed_mcp_tools()
                .into_iter()
                .map(|(exposed_name, def)| {
                    let plugin_name = ph
                        .get_plugin(&def.plugin_id)
                        .map(|s| s.name)
                        .unwrap_or_else(|| def.plugin_id.clone());
                    PluginMcpToolSpec {
                        plugin_id: def.plugin_id,
                        plugin_name,
                        tool_name: def.name,
                        exposed_name: Some(exposed_name),
                        description: def.description,
                        input_schema: def.input_schema,
                        output_schema: def.output_schema,
                        read_only: Some(def.annotations.read_only),
                        destructive: Some(def.annotations.destructive),
                        idempotent: Some(def.annotations.idempotent),
                    }
                })
                .collect()
        },
        move |plugin_id, tool_name, args| {
            let mut ph = call_host
                .lock()
                .map_err(|_| "plugin host mutex poisoned".to_owned())?;
            ph.invoke_mcp_tool(plugin_id, tool_name, args)
        },
    ))
}

impl AppState {
    /// Opens library state synchronously (used by tests and callers needing full immediate hydration).
    pub fn open(db_path_opt: Option<String>, demo: bool) -> anyhow::Result<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self::open_internal(db_path_opt, demo, false)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (db_path_opt, demo);
            Err(anyhow::anyhow!(
                "AppState::open requires a native SQLite backend; on wasm32 call AppState::open_with_backend instead"
            ))
        }
    }

    /// Fast first-paint startup for the desktop UI:
    /// synchronously loads only collections, saved searches, and the first 60 visible items
    /// (~15–25 ms), then hydrates the full 500-item page, group buckets, all tags, plugins,
    /// background services, and duplicate count off the GUI thread.
    pub fn open_fast(db_path_opt: Option<String>, demo: bool) -> anyhow::Result<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self::open_internal(db_path_opt, demo, !demo)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (db_path_opt, demo);
            Err(anyhow::anyhow!(
                "AppState::open_fast requires a native SQLite backend; on wasm32 call AppState::open_with_backend instead"
            ))
        }
    }

    /// Universal constructor accepting any [`SqlBackend`] implementation (e.g. `RusqliteBackend`
    /// on desktop or `JsSqlBackend` backed by `@sqlite.org/sqlite-wasm` on `wasm32-unknown-unknown`).
    pub fn open_with_backend(
        db: Box<dyn SqlBackend>,
        db_path: String,
        is_demo: bool,
        seed_demo: bool,
    ) -> anyhow::Result<Self> {
        if seed_demo {
            let sample_pdf = find_sample_pdf();
            seed_demo_library(&*db, sample_pdf.as_deref());
        }
        #[cfg(not(target_arch = "wasm32"))]
        let attachments_base_dir =
            if !is_demo && !db_path.trim().is_empty() && db_path != ":memory:" {
                PathBuf::from(&db_path)
                    .parent()
                    .map(|p| p.join("attachments").to_string_lossy().into_owned())
            } else {
                None
            };
        #[cfg(target_arch = "wasm32")]
        let attachments_base_dir: Option<String> = None;

        Self::build_from_backend(db, db_path, attachments_base_dir, is_demo, false)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn open_internal(
        db_path_opt: Option<String>,
        demo: bool,
        fast_boot: bool,
    ) -> anyhow::Result<Self> {
        let _open_span = TraceSpan::start("state_open", if fast_boot { "fast" } else { "sync" })
            .with_slow_warn(Duration::from_millis(250));
        let (db, db_path, attachments_base_dir, is_demo): (
            Box<dyn SqlBackend>,
            String,
            Option<String>,
            bool,
        ) = if demo {
            let db = RusqliteBackend::open_library(":memory:")?;
            let sample_pdf = find_sample_pdf();
            seed_demo_library(&db, sample_pdf.as_deref());
            (Box::new(db), ":memory:".to_owned(), None, true)
        } else if let Some(path) = db_path_opt {
            let base = if path == ":memory:" {
                None
            } else {
                PathBuf::from(&path)
                    .parent()
                    .map(|p| p.join("attachments").to_string_lossy().into_owned())
            };
            // One backup before this app first writes to an existing library; no backup, no open
            // (`library_backup::backup_once`).
            {
                let _span = TraceSpan::start("db_backup_open", "")
                    .with_slow_warn(Duration::from_millis(50));
                library_backup::backup_once(&path)?;
            }
            let db = {
                let _span = TraceSpan::start("sqlite_open_library", "")
                    .with_slow_warn(Duration::from_millis(50));
                RusqliteBackend::open_library(&path)?
            };
            (Box::new(db), path, base, false)
        } else {
            // Safe default: check user config dir DB, else fall back to in-memory demo so we never touch repo `data/library.sqlite`.
            let user_db = default_user_db_path();
            if let Some(p) = user_db.filter(|p| p.exists()) {
                let path = p.to_string_lossy().into_owned();
                let base = p
                    .parent()
                    .map(|d| d.join("attachments").to_string_lossy().into_owned());
                {
                    let _span = TraceSpan::start("db_backup_open", "")
                        .with_slow_warn(Duration::from_millis(50));
                    library_backup::backup_once(&path)?;
                }
                let db = {
                    let _span = TraceSpan::start("sqlite_open_library", "")
                        .with_slow_warn(Duration::from_millis(50));
                    RusqliteBackend::open_library(&path)?
                };
                (Box::new(db), path, base, false)
            } else {
                let db = RusqliteBackend::open_library(":memory:")?;
                let sample_pdf = find_sample_pdf();
                seed_demo_library(&db, sample_pdf.as_deref());
                (Box::new(db), ":memory:".to_owned(), None, true)
            }
        };
        Self::build_from_backend(db, db_path, attachments_base_dir, is_demo, fast_boot)
    }

    fn build_from_backend(
        db: Box<dyn SqlBackend>,
        db_path: String,
        attachments_base_dir: Option<String>,
        is_demo: bool,
        fast_boot: bool,
    ) -> anyhow::Result<Self> {
        trace_mark("db_open", if is_demo { "demo" } else { "local" });
        // `<library folder>/styles` is searched like the app's own styles folder.
        #[cfg(not(target_arch = "wasm32"))]
        maintenance_extra::register_library_styles(&db_path, is_demo);

        let (prefs, had_existing_prefs_on_load, prefs_problem, fulltext_settings, collection_styles) = {
            let _span = TraceSpan::start("prefs_styles_load", "")
                .with_slow_warn(Duration::from_millis(50));
            let LoadedPrefs {
                mut prefs,
                existed: had_existing_prefs_on_load,
                problem: prefs_problem,
            } = load_prefs(is_demo);
            let fulltext_settings = prefs.fulltext_settings.take().unwrap_or_else(|| {
                if is_demo || db_path == ":memory:" {
                    return Default::default();
                }
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(dir) = Path::new(&db_path)
                    .parent()
                    .and_then(Path::to_str)
                    .filter(|dir| !dir.is_empty())
                {
                    return zn_services::fulltext_sources::FullTextSettings::load_legacy(
                        &zn_db::files::storage::NativeFs,
                        dir,
                    );
                }
                Default::default()
            });
            let collection_styles = CollectionStyleStore::load(collection_style_path(is_demo));
            (
                prefs,
                had_existing_prefs_on_load,
                prefs_problem,
                fulltext_settings,
                collection_styles,
            )
        };
        let (read_state_file, initial_read_keys, read_meta) = {
            let _span = TraceSpan::start("read_state_open", "")
                .with_slow_warn(Duration::from_millis(50));
            let read_state_file = read_state_path(is_demo);
            let (initial_read_keys, read_meta) =
                read_state::open_read_state(read_state_file.as_deref(), is_demo);
            (read_state_file, initial_read_keys, read_meta)
        };
        let mut col_widths = default_column_widths();
        for (k, v) in prefs.column_widths {
            col_widths.insert(k, v);
        }
        let visible_columns = if prefs.visible_columns.is_empty() {
            default_visible_columns()
        } else {
            prefs.visible_columns
        };

        let defer_services = fast_boot && !is_demo;
        let (cite_runtime, translators, plugin_host, services) = {
            let _span = TraceSpan::start("services_runtime_init", "")
                .with_slow_warn(Duration::from_millis(50));
            let cite_runtime = if defer_services {
                Arc::new(CiteRuntime::new_fast())
            } else {
                Arc::new(CiteRuntime::new())
            };
            // Word, LibreOffice, Google Docs and the browser connector format with the app's engine
            cite_runtime.set_document_engine(cite_jobs::runtime_engine(prefs.cite_engine));
            cite_runtime.set_include_paper_urls(prefs.cite_paper_article_urls);
            let translators = TranslatorCatalog::discover_background();
            let plugin_context = build_plugin_host_context(
                &db_path,
                is_demo,
                attachments_base_dir.as_deref(),
                Arc::clone(&cite_runtime),
            );
            let (plugin_host, services) = if defer_services {
                let mut ph = PluginHostRuntime::empty();
                ph.set_host_context(plugin_context);
                (Arc::new(Mutex::new(ph)), ServicesManager::new())
            } else {
                let mut ph = PluginHostRuntime::discover();
                ph.set_host_context(plugin_context);
                let _ = ph.start_enabled_plugins();
                // File types that plugins open in the reader (DjVu, ...), kept current from now on.
                ph.publish_document_formats();
                let ph_arc = Arc::new(Mutex::new(ph));
                let mut svcs = ServicesManager::new();
                svcs.set_plugin_mcp_bridge(Some(make_plugin_mcp_bridge(Arc::clone(&ph_arc))));
                #[cfg(not(target_arch = "wasm32"))]
                svcs.set_cite_runtime(Arc::clone(&cite_runtime));
                let connector_db = if is_demo { None } else { Some(db_path.clone()) };
                let _ = svcs.start_default(connector_db);
                if !is_demo && !db_path.trim().is_empty() && db_path != ":memory:" {
                    svcs.start_db_watcher(&db_path);
                }
                (ph_arc, svcs)
            };
            (cite_runtime, translators, plugin_host, services)
        };
        let (extra_state, proxy_config) = {
            let _span = TraceSpan::start("extra_proxy_load", "")
                .with_slow_warn(Duration::from_millis(50));
            let extra_state = menus_extra::ExtraState::open(is_demo);
            let proxy_config = if cfg!(test) {
                Default::default()
            } else {
                platform_config_dir("zotero-next-gpui")
                    .as_deref()
                    .map(zn_services::proxies::ProxyConfig::load)
                    .unwrap_or_default()
            };
            (extra_state, proxy_config)
        };
        let zotero_sync = {
            let _span = TraceSpan::start("sync_account_load", "")
                .with_slow_warn(Duration::from_millis(50));
            sync_account::ZoteroSyncAccountState::load(is_demo)
        };
        let svc_st = services.status();
        let sync_conflicts = services.sync_conflicts();
        let fulltext_progress = services.fulltext_progress();
        let citeproc_ready = cite_runtime.citeproc_available();
        let translator_count = translators.count();
        let plugin_count = plugin_host
            .lock()
            .map(|ph| ph.list_plugins().len())
            .unwrap_or(0);
        trace_mark(
            "services_init",
            &format!(
                "deferred={} translators={} plugins={}",
                defer_services, translator_count, plugin_count
            ),
        );

        let mut state = Self {
            db,
            db_path,
            fast_boot,
            #[cfg(not(target_arch = "wasm32"))]
            fulltext_index_progress: None,
            #[cfg(not(target_arch = "wasm32"))]
            fulltext_missing_scan_in_flight: Arc::new(AtomicBool::new(false)),
            attachments_base_dir,
            is_demo,
            cite_runtime,
            translators,
            plugin_host,
            plugins_ui_stale: false,
            plugin_sections_stale: false,
            plugin_sections_rendering: false,
            services,
            active_tab: ActiveTab::Library,
            reader_tabs: Vec::new(),
            note_tabs: Vec::new(),
            new_tabs: Vec::new(),
            next_new_tab_seq: 1,
            tab_strip_order: vec![ActiveTab::Library],
            tab_split: None,
            #[cfg(not(target_arch = "wasm32"))]
            institutional_pdf: Default::default(),
            settings_open: false,
            left_open: prefs.left_open,
            right_open: prefs.right_open,
            show_menubar: prefs.show_menubar,
            custom_titlebar: prefs.custom_titlebar,
            active_custom_titlebar: false,
            top_chrome_override: None,
            system_dark: false,
            sidebar_width: prefs.sidebar_width,
            itempane_width: prefs.itempane_width,
            itempane_header_mode: prefs.itempane_header_mode,
            collections_fraction: 0.62,
            library_section_open: prefs.library_section_open,
            collections_section_open: prefs.collections_section_open,
            tags_section_open: !fast_boot && prefs.tags_section_open,
            show_auto_tags: prefs.show_auto_tags,
            elastic_scrolling: prefs.elastic_scrolling,
            libraries: Vec::new(),
            library_id: USER_LIBRARY,
            view: LibraryView::MyLibrary,
            collections: Vec::new(),
            recent_collection_keys: Vec::new(),
            expanded_collections: HashSet::new(),
            collection_styles,
            saved_searches: Vec::new(),
            saved_search_defs: Vec::new(),
            tags: Vec::new(),
            auto_only_tags: HashSet::new(),
            tags_loaded: false,
            tags_loading: false,
            tags_library_id: None,
            #[cfg(not(target_arch = "wasm32"))]
            bg_tags_rx: None,
            tag_colors: HashMap::new(),
            tag_filter: Vec::new(),
            tag_search_query: String::new(),
            duplicate_count: 0,
            filter_query: String::new(),
            active_advanced_search: None,
            active_advanced_search_tree: None,
            active_advanced_search_level: zn_search::searches::types::SearchResultLevel::TopLevelItems,
            saved_search_prompt_save: false,
            search_pending: false,
            search_generation: 0,
            select_first_after_query: false,
            filter_query_runs: 0,
            qmode: prefs.qmode,
            view_mode: prefs.view_mode,
            card_density: prefs.card_density,
            card_tile_mode: prefs.card_tile_mode,
            card_fetch_site_icons: prefs.card_fetch_site_icons,
            show_card_tags: prefs.show_card_tags,
            show_card_star: prefs.show_card_star,
            show_card_icons: prefs.show_card_icons,
            show_card_abstract: prefs.show_card_abstract,
            show_card_venue: prefs.show_card_venue,
            show_card_doi: prefs.show_card_doi,
            show_card_citekey: prefs.show_card_citekey,
            show_card_actions: prefs.show_card_actions,
            show_card_action_primary: prefs.show_card_action_primary,
            show_card_action_webpage: prefs.show_card_action_webpage,
            show_card_action_cite: prefs.show_card_action_cite,
            show_card_action_quick_copy: prefs.show_card_action_quick_copy,
            show_list_checkboxes: prefs.show_list_checkboxes,
            show_unread_dots: prefs.show_unread_dots,
            group_by: prefs.group_by,
            sort_levels: prefs.sort_levels,
            collapsed_groups: HashSet::new(),
            visible_columns,
            column_widths: col_widths,
            pending_table_column_action: None,
            pending_reader_jump: None,
            items: Vec::new(),
            items_revision: 1,
            total_items: 0,
            groups: Vec::new(),
            fulltext_hits: Vec::new(),
            fulltext_total: 0,
            semantic: SemanticRuntimeState {
                enabled: prefs.semantic_search_enabled,
                index_pdf_chunks: prefs.semantic_index_pdf_chunks,
                model_name: if prefs.semantic_endpoint_url.trim().is_empty() {
                    zn_search::semantic::BEKKO_LOCAL_MODEL.name.to_owned()
                } else {
                    zn_search::semantic::BEKKO_REMOTE_MODEL.name.to_owned()
                },
                endpoint_url: prefs.semantic_endpoint_url,
                ..SemanticRuntimeState::default()
            },
            hybrid_search_hits: Vec::new(),
            selected_keys: Vec::new(),
            selection_set_cache: RefCell::new(SelectionSetCache::default()),
            primary_selected: None,
            focus_index: 0,
            expanded_items: HashSet::new(),
            item_children: HashMap::new(),
            selected_detail: None,
            read_keys: initial_read_keys,
            read_state_path: read_state_file,
            read_meta,
            extra: extra_state,
            active_itempane_section: "info".into(),
            collapsed_itempane_sections: HashSet::new(),
            item_section_order: merge_section_order(&prefs.item_section_order),
            item_menu: crate::item_menu::ItemMenuLayout::from_prefs(
                &prefs.item_menu_order,
                &prefs.item_menu_switches,
            ),
            detached_sections: Vec::new(),
            layout_editing: false,
            dragging_section: None,
            pending_section_moves: Vec::new(),
            editing_note_key: None,
            editing_field: None,
            pending_title_edit: None,
            pending_attach_form: None,
            pending_section_jump: None,
            settings_section: "appearance".into(),
            settings_query: String::new(),
            theme_mode: prefs.theme_mode,
            color_scheme: prefs.color_scheme,
            custom_accent: prefs.custom_accent,
            font_choice: prefs.font_choice,
            base_font_size: prefs.base_font_size,
            title_font: prefs.title_font,
            card_surface: prefs.card_surface,
            section_header: prefs.section_header,
            base_palette: prefs.base_palette,
            contrast_level: prefs.contrast_level,
            corner_style: prefs.corner_style,
            item_header_style: prefs.item_header_style,
            journal_color_style: prefs.journal_color_style,
            custom_journal: prefs.custom_journal,
            custom_theme: prefs.custom_theme,
            cite_engine: prefs.cite_engine,
            cite_paper_article_urls: prefs.cite_paper_article_urls,
            cite_style: prefs.cite_style,
            citeproc_js_installing: false,
            citeproc_js_error: None,
            universal_picker_hotkey_enabled: prefs.universal_picker_hotkey_enabled,
            universal_picker_hotkey: prefs.universal_picker_hotkey,
            universal_picker_default_format: prefs.universal_picker_default_format,
            universal_picker_last_format: prefs.universal_picker_last_format,
            universal_picker_latex_command: prefs.universal_picker_latex_command,
            universal_picker_pinned: prefs.universal_picker_pinned,
            universal_picker_edge_tab_enabled: prefs.universal_picker_edge_tab_enabled,
            edge_cite_sidebar_open: false,
            edge_cite_sidebar_width: prefs
                .edge_cite_sidebar_width
                .clamp(EDGE_CITE_SIDEBAR_MIN_W, EDGE_CITE_SIDEBAR_MAX_W),
            edge_cite_sidebar_focus_on_open: true,
            universal_hotkey_status: if prefs.universal_picker_hotkey_enabled {
                "Initializing…".to_owned()
            } else {
                "Disabled".to_owned()
            },
            universal_picker_seq: 0,
            rich_clipboard_writer: None,
            rich_clipboard_reader: None,
            system_paste_fn: None,
            doc_watch: {
                let mut mgr = zn_services::DocWatchManager::new();
                mgr.restore_configs(prefs.watched_documents);
                mgr
            },
            #[cfg(not(target_arch = "wasm32"))]
            doc_watch_last_poll: None,
            #[cfg(not(target_arch = "wasm32"))]
            doc_watch_in_flight: std::collections::HashSet::new(),
            reader_default_zoom: prefs.reader_default_zoom,
            reader_appearance: prefs.reader_appearance,
            reader_scroll_mode: prefs.reader_scroll_mode,
            reader_spread_mode: prefs.reader_spread_mode,
            reader_open_reading_view: prefs.reader_open_reading_view,
            pdf_gpu_rendering: prefs.pdf_gpu_rendering,
            // API keys are loaded from the keychain when Read Aloud is first used.
            read_aloud: prefs.read_aloud.sanitized(),
            read_aloud_seq: 0,
            read_aloud_voices: Default::default(),
            native_note_editor: prefs.native_note_editor,
            window_frame: prefs.window_frame,
            shortcuts: ShortcutRegistry::from_overrides(&prefs.shortcut_overrides),
            shortcuts_revision: 0,
            auto_attach_pdfs: prefs.auto_attach_pdfs,
            auto_tag: prefs.auto_tag,
            prefer_site_translators: prefs.prefer_site_translators,
            auto_download_zotero_translators: prefs.auto_download_zotero_translators,
            translator_hint_shown: false,
            translator_sync_busy: false,
            translator_sync_error: None,
            openurl_resolver: prefs.openurl_resolver,
            fulltext_settings,
            sync_status: SyncState::Idle,
            sync_conflicts,
            web_sync: WebSyncTracker::default(),
            fulltext_progress,
            pdf_metadata_progress: PdfMetadataProgress::default(),
            add_identifier_progress: None,
            oauth_callback_url: None,
            oauth_last_payload: None,
            oauth_listener: None,
            plugins: PluginUiRegistry::default(),
            service_status: ServiceStatus {
                connector_running: svc_st.running,
                // 0 = the local server has not bound a port yet.
                connector_port: svc_st.port.unwrap_or(0),
                api_port: svc_st.api_port.unwrap_or(0),
                zotero_port_state: svc_st.zotero_port_state,
                word_processor_running: svc_st.word_processor_running,
                word_processor_port: svc_st.word_processor_port.unwrap_or(0),
                word_processor_port_state: svc_st.word_processor_port_state,
                zotero_compat: svc_st.compat_settings,
                mcp_enabled: svc_st.running,
                translator_count,
                citeproc_ready,
                wasmtime_ready: cfg!(not(target_arch = "wasm32")),
                zotero_username: None,
                webdav_url: None,
            },
            pending_window_activate: false,
            pending_reveal_activate: false,
            pending_scroll_to_item: None,
            pending_reveal_after_load: None,
            pending_thumb_prewarms: Vec::new(),
            integrations_status: zn_services::IntegrationsStatus::default(),
            integrations_loaded: false,
            integrations_busy: None,
            connector_setup_notice: None,
            connector_probe_started: false,
            remote_daemon_dialog_id: None,
            #[cfg(not(target_arch = "wasm32"))]
            remote_daemon_poll_in_flight: Arc::new(AtomicBool::new(false)),
            #[cfg(not(target_arch = "wasm32"))]
            remote_daemon_next_poll_at: None,
            #[cfg(not(target_arch = "wasm32"))]
            remote_daemon_backoff_ms: 0,
            duplicate_groups: Vec::new(),
            duplicates_loading: false,
            duplicate_merge: None,
            reference_updates: None,
            reference_updates_generation: 0,
            duplicates_loaded: false,
            duplicates_library_id: None,
            duplicates_generation: 0,
            boot_generation: 0,
            #[cfg(target_arch = "wasm32")]
            wasm_hydration_gen: 0,
            import_in_progress: false,
            export_in_progress: false,
            #[cfg(not(target_arch = "wasm32"))]
            reload_generation: 0,
            #[cfg(not(target_arch = "wasm32"))]
            bg_hydrate_rx: None,
            #[cfg(not(target_arch = "wasm32"))]
            bg_hydrate_cancel: None,
            bg_hydrate_batches: 0,
            external_open_hook: None,
            metadata_http_hook: None,
            #[cfg(not(target_arch = "wasm32"))]
            fulltext_pdf_finder: None,
            proxy_config,
            #[cfg(not(target_arch = "wasm32"))]
            bg_services_rx: None,
            #[cfg(not(target_arch = "wasm32"))]
            cite_prewarmed_style: None,
            cite_preview_text: String::new(),
            cite_preview_citation: String::new(),
            cite_preview_comparison: None,
            cite_preview_compare_all: true,
            cite_preview_sample: CitePreviewSample::default(),
            cite_preview_active: None,
            cite_preview_pending: false,
            cite_preview_generation: 0,
            cite_preview_request: None,
            style_preview: style_preview::StylePreviewState::default(),
            pending_drag_out: None,
            open_menu: None,
            open_dialog: None,
            toasts: Vec::new(),
            notifications: Vec::new(),
            unread_notifications: 0,
            notification_tray_open: false,
            pending_update_action: None,
            ignored_update_version: None,
            next_toast_id: 1,
            next_toast_hide_token: 1,
            export_collection_key: None,
            #[cfg(not(target_arch = "wasm32"))]
            plugin_lifecycle_subs: Vec::new(),
            bbt: Default::default(),
            live_bib: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            zotero_local: Default::default(),
            zotero_sync,
            watched_folders: prefs.watched_folders,
            watched_folders_rt: Default::default(),
            last_seen_version: prefs.last_seen_version,
            had_existing_prefs_on_load,
            pending_group_attachment_confirm: None,
            storage_quota_exceeded: None,
            library_read_only: false,
            library_read_only_reason: None,
            prefs_save_blocked: matches!(prefs_problem, Some(PrefsProblem::Unreadable)),
            #[cfg(not(target_arch = "wasm32"))]
            quit_flush: None,
            undo_stack: crate::undo::UndoStack::new(),
            annotations_revision: 0,
            reader_tab_page_labels: HashMap::new(),
            pinned_tabs: HashSet::new(),
            closed_tab_history: Vec::new(),
            tabs_switcher_open: false,
            pending_new_window_request: false,
            extra_library_tabs: Vec::new(),
            active_library_tab_id: None,
            next_library_tab_seq: 1,
            selected_views: Vec::new(),
            plugin_blocklist: zn_plugin_sup::PluginBlocklist::default_empty(),
        };
        let initial_theme_json = state.build_theme_tokens().to_extension_theme_json();
        state.services.set_ui_theme(initial_theme_json);
        if let Some(problem) = prefs_problem {
            state.report_prefs_problem(&problem);
        }

        #[cfg(not(target_arch = "wasm32"))]
        if fast_boot && !is_demo {
            state.reload_fast_first_paint_sync();
            state.init_semantic_index();
            if let Some(first) = state.items.first().map(|i| i.key.clone()) {
                state.selected_keys = vec![first.clone()];
                state.primary_selected = Some(first.clone());
                let _span = TraceSpan::start("initial_selected_detail", "")
                    .with_slow_warn(Duration::from_millis(50));
                state.load_selected_detail_sync();
            }
            state.sync_services_selection();
            state.sync_translator_status_bridge();
            state.spawn_background_services();
            state.spawn_background_hydration();
        } else {
            state.sync_plugins_ui();
            state.reload_all_sync();
            state.init_semantic_index();
            if let Some(first) = state.items.first().map(|i| i.key.clone()) {
                state.selected_keys = vec![first.clone()];
                state.primary_selected = Some(first.clone());
                state.load_selected_detail_sync();
            }
            state.sync_services_selection();
            state.sync_translator_status_bridge();
            state.sync_watched_folders_service();
        }
        #[cfg(target_arch = "wasm32")]
        {
            state.sync_plugins_ui();
            state.reload_all_sync();
            state.init_semantic_index();
            if let Some(first) = state.items.first().map(|i| i.key.clone()) {
                state.selected_keys = vec![first.clone()];
                state.primary_selected = Some(first.clone());
                state.load_selected_detail_sync();
            }
            state.sync_services_selection();
            state.sync_watched_folders_service();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _span = TraceSpan::start("local_sync_open", "")
                .with_slow_warn(Duration::from_millis(50));
            state.start_zotero_local_sync_on_open();
        }
        {
            #[cfg(not(target_arch = "wasm32"))]
            let local_on = state.zotero_local_is_on();
            #[cfg(target_arch = "wasm32")]
            let local_on = false;
            let saved_library = !state.is_demo
                && !state.db_path.trim().is_empty()
                && state.db_path != ":memory:";
            let account = state.zotero_sync.account().clone();
            if saved_library && !local_on && account.key_set && account.user_id > 0 {
                if !account.username.trim().is_empty() {
                    state.service_status.zotero_username = Some(account.username.clone());
                }
                if matches!(state.sync_status, SyncState::Idle) {
                    state.sync_status =
                        SyncState::Synced(format!("Connected as {}", account.account_label()));
                }
            }
        }
        trace_mark(
            "state_ready",
            &format!(
                "items={} loaded={} fast={}",
                state.total_items,
                state.items.len(),
                fast_boot
            ),
        );
        // Defer citation preview formatting until Settings → Citations is opened so startup stays instantaneous.
        Ok(state)
    }

    pub fn db(&self) -> &dyn SqlBackend {
        &*self.db
    }

    /// Returns the library file path when opening a secondary read-only SQLite connection
    /// off the UI thread is safe (native, non-demo, non-empty, non-`:memory:`).
    pub fn db_path_for_readonly(&self) -> Option<String> {
        self.async_ui_ops_ok().then(|| self.db_path.clone())
    }

    fn theme_appearance(&self) -> ThemeAppearance {
        ThemeAppearance {
            base_palette: self.base_palette,
            contrast: self.contrast_level,
            corners: self.corner_style,
            title_font: self.title_font,
            card_surface: self.card_surface,
            section_header: self.section_header,
            item_header: self.item_header_style,
            journal_color: self.journal_color_style,
            custom_journal: self.custom_journal.clone(),
            custom_theme: self.custom_theme.clone(),
        }
    }

    pub fn build_theme_tokens(&self) -> ThemeTokens {
        ThemeTokens::build_with_appearance(
            self.theme_mode,
            self.system_dark,
            self.color_scheme,
            &self.custom_accent,
            self.font_choice,
            self.base_font_size,
            self.theme_appearance(),
        )
    }

    pub fn apply_theme(&mut self, cx: &mut Context<Self>) {
        zn_ui_theme::ensure_font_choice_loaded(cx, self.font_choice);
        let tokens = self.build_theme_tokens();
        zn_ui_theme::ensure_font_family_loaded(cx, tokens.font_title.as_ref());
        self.services.set_ui_theme(tokens.to_extension_theme_json());
        cx.set_global(tokens);
        self.save_prefs_now();
        cx.notify();
    }

    /// Exports the current Light and Dark theme tokens plus appearance settings as pretty JSON.
    pub fn export_current_theme_json(&self) -> String {
        let appearance = self.theme_appearance();
        let light = ThemeTokens::build_with_appearance(
            ThemeMode::Light,
            false,
            self.color_scheme,
            &self.custom_accent,
            self.font_choice,
            self.base_font_size,
            appearance.clone(),
        );
        let dark = ThemeTokens::build_with_appearance(
            ThemeMode::Dark,
            true,
            self.color_scheme,
            &self.custom_accent,
            self.font_choice,
            self.base_font_size,
            appearance,
        );
        let name = self.custom_theme.as_ref().and_then(|ct| ct.name.as_deref());
        ThemeTokens::export_theme_json(&light, &dark, name)
    }

    fn apply_custom_theme_json_inner(&mut self, raw: &str) -> Result<String, String> {
        let parsed = CustomThemeOverrides::from_json(raw)?;
        let count = parsed.override_count();
        let name = parsed
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.custom_theme = Some(parsed);
        let noun = if count == 1 { "override" } else { "overrides" };
        let summary = match name {
            Some(title) => format!("Applied custom theme '{title}' ({count} {noun})"),
            None => format!("Applied custom theme ({count} {noun})"),
        };
        Ok(summary)
    }

    /// Parses and validates a custom theme JSON payload, stores it, and applies it immediately.
    pub fn import_custom_theme_json(
        &mut self,
        raw: &str,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let summary = self.apply_custom_theme_json_inner(raw)?;
        self.apply_theme(cx);
        Ok(summary)
    }

    /// Removes the active custom theme override and reapplies the base appearance tokens.
    pub fn clear_custom_theme(&mut self, cx: &mut Context<Self>) {
        self.custom_theme = None;
        self.apply_theme(cx);
    }

    fn reset_appearance_fields(&mut self) {
        self.color_scheme = ColorSchemeId::Paper;
        self.custom_accent = "#2f6fdc".into();
        self.font_choice = FontChoice::Inter;
        self.base_font_size = 13.0;
        self.title_font = TitleFontChoice::default();
        self.card_surface = CardSurfaceStyle::default();
        self.section_header = SectionHeaderStyle::default();
        self.base_palette = BasePalette::default();
        self.contrast_level = ContrastLevel::default();
        self.corner_style = CornerStyle::default();
        self.item_header_style = ItemHeaderStyle::default();
        self.journal_color_style = JournalColorStyle::default();
        self.custom_journal = default_custom_journal();
        self.custom_theme = None;
    }

    /// Resets appearance customization to defaults while keeping `theme_mode` unchanged.
    pub fn reset_appearance_defaults(&mut self, cx: &mut Context<Self>) {
        self.reset_appearance_fields();
        self.apply_theme(cx);
    }

    pub fn save_prefs_now(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_demo || self.prefs_save_blocked {
                return;
            }
            let prefs = PersistedPrefs {
                theme_mode: self.theme_mode,
                color_scheme: self.color_scheme,
                custom_accent: self.custom_accent.clone(),
                font_choice: self.font_choice,
                base_font_size: self.base_font_size,
                title_font: self.title_font,
                card_surface: self.card_surface,
                section_header: self.section_header,
                base_palette: self.base_palette,
                contrast_level: self.contrast_level,
                corner_style: self.corner_style,
                item_header_style: self.item_header_style,
                journal_color_style: self.journal_color_style,
                custom_journal: self.custom_journal.clone(),
                custom_theme: self.custom_theme.clone(),
                view_mode: self.view_mode,
                group_by: self.group_by,
                sort_levels: self.sort_levels.clone(),
                qmode: self.qmode,
                left_open: self.left_open,
                right_open: self.right_open,
                sidebar_width: self.sidebar_width,
                itempane_width: self.itempane_width,
                itempane_header_mode: self.itempane_header_mode,
                cite_engine: self.cite_engine,
                cite_paper_article_urls: self.cite_paper_article_urls,
                cite_style: self.cite_style.clone(),
                card_density: self.card_density,
                card_tile_mode: self.card_tile_mode,
                card_fetch_site_icons: self.card_fetch_site_icons,
                show_unread_dots: self.show_unread_dots,
                show_card_tags: self.show_card_tags,
                show_card_star: self.show_card_star,
                show_card_icons: self.show_card_icons,
                show_card_abstract: self.show_card_abstract,
                show_card_venue: self.show_card_venue,
                show_card_doi: self.show_card_doi,
                show_card_citekey: self.show_card_citekey,
                show_card_actions: self.show_card_actions,
                show_card_action_primary: self.show_card_action_primary,
                show_card_action_webpage: self.show_card_action_webpage,
                show_card_action_cite: self.show_card_action_cite,
                show_card_action_quick_copy: self.show_card_action_quick_copy,
                show_list_checkboxes: self.show_list_checkboxes,
                visible_columns: self.visible_columns.clone(),
                column_widths: self.column_widths.clone(),
                native_note_editor: self.native_note_editor,
                shortcut_overrides: self.shortcuts.overrides().clone(),
                item_section_order: crate::item_sections::section_order_to_ids(
                    &self.item_section_order,
                ),
                show_menubar: self.show_menubar,
                custom_titlebar: self.custom_titlebar,
                library_section_open: self.library_section_open,
                collections_section_open: self.collections_section_open,
                tags_section_open: self.tags_section_open,
                show_auto_tags: self.show_auto_tags,
                elastic_scrolling: self.elastic_scrolling,
                reader_default_zoom: self.reader_default_zoom.clone(),
                reader_appearance: self.reader_appearance.clone(),
                reader_scroll_mode: self.reader_scroll_mode.clone(),
                reader_spread_mode: self.reader_spread_mode.clone(),
                reader_open_reading_view: self.reader_open_reading_view,
                pdf_gpu_rendering: self.pdf_gpu_rendering,
                auto_attach_pdfs: self.auto_attach_pdfs,
                auto_tag: self.auto_tag,
                prefer_site_translators: self.prefer_site_translators,
                auto_download_zotero_translators: self.auto_download_zotero_translators,
                openurl_resolver: self.openurl_resolver.clone(),
                fulltext_settings: Some(self.fulltext_settings.clone()),
                item_menu_order: self.item_menu.to_prefs().0,
                item_menu_switches: self.item_menu.to_prefs().1,
                window_frame: self.window_frame.clone(),
                watched_folders: self.watched_folders.clone(),
                universal_picker_hotkey_enabled: self.universal_picker_hotkey_enabled,
                universal_picker_hotkey: self.universal_picker_hotkey.clone(),
                universal_picker_default_format: self.universal_picker_default_format,
                universal_picker_last_format: self.universal_picker_last_format,
                universal_picker_latex_command: self.universal_picker_latex_command.clone(),
                universal_picker_pinned: self.universal_picker_pinned,
                universal_picker_edge_tab_enabled: self.universal_picker_edge_tab_enabled,
                edge_cite_sidebar_width: self.edge_cite_sidebar_width,
                watched_documents: self.doc_watch.configs(),
                read_aloud: self.read_aloud.clone(),
                last_seen_version: self.last_seen_version.clone(),
                semantic_search_enabled: self.semantic.enabled,
                semantic_index_pdf_chunks: self.semantic.index_pdf_chunks,
                semantic_endpoint_url: self.semantic.endpoint_url.clone(),
            };
            if let Some(path) = prefs_file_path() {
                if let Ok(json) = serde_json::to_string_pretty(&prefs) {
                    if bg_persist::should_persist_sync() {
                        let _ = bg_persist::write_file_atomic(&path, &json);
                    } else {
                        bg_persist::enqueue(path, json);
                    }
                }
            }
        }
    }

    /// Turn "Include URLs of paper articles in references" on or off, save it, and refresh the
    /// citation preview so it shows the change.
    pub fn set_cite_paper_article_urls(&mut self, include: bool, cx: &mut Context<Self>) {
        self.cite_paper_article_urls = include;
        self.cite_runtime.set_include_paper_urls(include);
        self.refresh_cite_preview(cx);
        self.save_prefs_now();
        cx.notify();
    }

    /// Tell the user their settings file could not be used. The message stays until dismissed.
    fn report_prefs_problem(&mut self, problem: &PrefsProblem) {
        let detail = match problem {
            PrefsProblem::MovedAside(kept) => format!(
                "Zinc started with default settings. Your old file was kept as {}.",
                kept.display()
            ),
            PrefsProblem::Unreadable => {
                "Zinc started with default settings and will not save changes to them, so the old file stays as it is."
                    .to_owned()
            }
        };
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        self.push_toast(
            id,
            "Your settings could not be read".to_owned(),
            Some(detail),
            ToastKind::Error,
        );
    }

    /// Change the active citation formatting engine, sync it to document sessions (Word,
    /// LibreOffice, Google Docs), refresh the live preview, and persist the preference.
    pub fn set_cite_engine(&mut self, engine: CiteEngine, cx: &mut Context<Self>) {
        self.cite_engine = engine;
        self.cite_runtime.set_document_engine(runtime_engine(engine));
        self.ensure_cite_preview(cx);
        self.save_prefs_now();
        cx.notify();
    }

    /// Current installation status of optional `citeproc-js` (`citeproc_commonjs.js`).
    pub fn citeproc_js_status(&self) -> zn_cite_runtime::CiteprocJsStatus {
        zn_cite_runtime::citeproc_js_status()
    }

    /// Re-scan disk for `citeproc_commonjs.js`, hot-reload the live `CiteRuntime`, and refresh
    /// citation previews without restarting Zinc.
    pub fn refresh_citeproc_js_runtime(&mut self, cx: &mut Context<Self>) {
        let _ = self.cite_runtime.reload_citeproc_js();
        self.service_status.citeproc_ready = self.cite_runtime.citeproc_available();
        self.refresh_cite_preview(cx);
        cx.notify();
    }

    /// Download and verify upstream `citeproc-js` (`citeproc_commonjs.js`, CPAL-1.0 / AGPL-3.0,
    /// unbundled) into Zinc's per-user vendor folder and hot-reload `CiteRuntime` in place.
    pub fn install_optional_citeproc_js(
        &mut self,
        select_after_install: bool,
        cx: &mut Context<Self>,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.citeproc_js_installing {
                return;
            }
            self.citeproc_js_installing = true;
            self.citeproc_js_error = None;
            // Windows cannot replace a program that is still running: stop the old worker.
            self.cite_runtime.set_citeproc_path(None);
            cx.notify();

            let vendor_dir = zn_cite_runtime::user_vendor_dir();
            let source_url = zn_cite_runtime::CITEPROC_JS_TARBALL_URL.to_owned();
            let expected_sha = zn_cite_runtime::CITEPROC_JS_TARBALL_SHA256.to_owned();

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        zn_cite_runtime::download_and_install_citeproc_js(
                            &vendor_dir,
                            &source_url,
                            Some(&expected_sha),
                        )
                    })
                    .await;

                let _ = this.update(cx, |st, cx| {
                    st.citeproc_js_installing = false;
                    match res {
                        Ok(installed) => {
                            let _ = st.cite_runtime.reload_citeproc_js();
                            st.service_status.citeproc_ready =
                                st.cite_runtime.citeproc_available();
                            st.citeproc_js_error = None;
                            if select_after_install {
                                st.cite_engine = CiteEngine::Citeproc;
                                st.cite_runtime
                                    .set_document_engine(runtime_engine(CiteEngine::Citeproc));
                                st.save_prefs_now();
                            }
                            st.prewarm_citations();
                            st.refresh_cite_preview(cx);
                            st.toast(
                                format!("Installed citeproc-js ({})", installed.version),
                                Some(
                                    "Ready to use immediately — no restart needed.".to_owned(),
                                ),
                                ToastKind::Success,
                                cx,
                            );
                        }
                        Err(err) => {
                            // Go back to whatever was installed before.
                            let _ = st.cite_runtime.reload_citeproc_js();
                            let msg = err.to_string();
                            st.citeproc_js_error = Some(msg.clone());
                            st.toast(
                                "citeproc-js download failed",
                                Some(msg),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = select_after_install;
            self.toast(
                "Automatic citeproc-js install is available in Zinc Desktop",
                None,
                ToastKind::Info,
                cx,
            );
        }
    }

    /// Remove the user-installed `citeproc_commonjs.js` from `<data_dir>/vendor/`, hot-reload
    /// `CiteRuntime`, and fall back cleanly to built-in `citeproc-rs` if it was active.
    pub fn remove_optional_citeproc_js(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.citeproc_js_installing {
                return;
            }
            self.citeproc_js_installing = true;
            self.citeproc_js_error = None;
            // Windows cannot delete a program that is still running. The worker is stopped off
            // this thread, so the removal waits for it to exit, off this thread too.
            self.cite_runtime.set_citeproc_path(None);
            cx.notify();

            let vendor_dir = zn_cite_runtime::user_vendor_dir();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let mut attempts_left = 50;
                let result = loop {
                    let dir = vendor_dir.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move { zn_cite_runtime::remove_user_citeproc_js(&dir) })
                        .await;
                    attempts_left -= 1;
                    if result.is_ok() || attempts_left == 0 {
                        break result;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                };
                let _ = this.update(cx, |st, cx| {
                    st.citeproc_js_installing = false;
                    let remaining = st.cite_runtime.reload_citeproc_js();
                    st.service_status.citeproc_ready = st.cite_runtime.citeproc_available();
                    match result {
                        Ok(removed) => {
                            let mut reverted = false;
                            if remaining.is_none() && st.cite_engine == CiteEngine::Citeproc {
                                st.cite_engine = CiteEngine::CiteprocRs;
                                st.cite_runtime
                                    .set_document_engine(runtime_engine(CiteEngine::CiteprocRs));
                                st.save_prefs_now();
                                reverted = true;
                            }
                            st.refresh_cite_preview(cx);
                            if removed {
                                let detail = if reverted {
                                    "Switched formatting mode back to built-in citeproc-rs."
                                } else {
                                    "Removed user-installed citeproc_commonjs.js."
                                };
                                st.toast(
                                    "Removed citeproc-js",
                                    Some(detail.to_owned()),
                                    ToastKind::Info,
                                    cx,
                                );
                            }
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            st.citeproc_js_error = Some(msg.clone());
                            st.toast(
                                "Could not remove citeproc-js",
                                Some(msg),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
        }
    }

    /// Snapshot of installed WASM web-extractor plugins and optional Zotero site translators for
    /// Settings > Plugins. Non-blocking so it is safe to call on every UI render.
    pub fn web_extractors_status(&self) -> WebExtractorsStatus {
        let wasm_extractors = self
            .plugin_host
            .try_lock()
            .map(|ph| ph.list_web_extractors())
            .unwrap_or_default();

        let (translator_count, web_translator_count, translator_dir, translator_commit, translator_fetched_at, is_user_synced_dir) =
            if self.translators.is_ready() {
                let count = self.translators.count();
                let web_count = self.translators.list_web().len();
                #[cfg(not(target_arch = "wasm32"))]
                let (dir_str, commit, fetched_at, is_user_dir) = {
                    let user_dir = zn_wasm_runtime::default_user_translators_dir();
                    if let Some(dir) = self.translators.source_dir() {
                        let info = zn_wasm_runtime::read_translator_source_info(dir);
                        let is_user = dir == user_dir.as_path();
                        (
                            Some(dir.display().to_string()),
                            info.as_ref().and_then(|i| i.commit.clone()),
                            info.as_ref().and_then(|i| i.fetched_at.clone()),
                            is_user,
                        )
                    } else {
                        (None, None, None, false)
                    }
                };
                #[cfg(target_arch = "wasm32")]
                let (dir_str, commit, fetched_at, is_user_dir): (
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    bool,
                ) = (None, None, None, false);
                (count, web_count, dir_str, commit, fetched_at, is_user_dir)
            } else {
                (self.translators.count(), 0, None, None, None, false)
            };

        #[cfg(not(target_arch = "wasm32"))]
        let default_translators_dir = Some(
            zn_wasm_runtime::default_user_translators_dir()
                .display()
                .to_string(),
        );
        #[cfg(target_arch = "wasm32")]
        let default_translators_dir: Option<String> = None;

        WebExtractorsStatus {
            translator_count,
            web_translator_count,
            translator_dir,
            default_translators_dir,
            translator_commit,
            translator_fetched_at,
            is_user_synced_dir,
            sync_busy: self.translator_sync_busy,
            last_sync_error: self.translator_sync_error.clone(),
            prefer_site_translators: self.prefer_site_translators,
            auto_download_zotero_translators: self.auto_download_zotero_translators,
            wasm_extractors,
        }
    }

    /// Push the current optional Zotero translators snapshot into the local HTTP server so
    /// `GET /api/translators/status` reflects live Desktop state without coupling `zn-services`
    /// to `zn-wasm-runtime`.
    pub(crate) fn sync_translator_status_bridge(&self) {
        let st = self.web_extractors_status();
        self.services.set_translator_status(
            zn_services::connector_server::TranslatorStatusSnapshot {
                installed: st.translator_count > 0,
                translator_count: st.translator_count,
                web_translator_count: st.web_translator_count,
                translator_dir: st.translator_dir,
                commit: st.translator_commit,
                fetched_at: st.translator_fetched_at,
                sync_busy: st.sync_busy,
                last_sync_error: st.last_sync_error,
                auto_download_enabled: st.auto_download_zotero_translators,
                prefer_site_translators: st.prefer_site_translators,
            },
        );
    }

    /// Toggle whether optional installed Zotero site translators run before Zinc's built-in Rust
    /// HTML metadata extractor when capturing a web URL.
    pub fn set_prefer_site_translators(&mut self, prefer: bool, cx: &mut Context<Self>) {
        if self.prefer_site_translators == prefer {
            return;
        }
        self.prefer_site_translators = prefer;
        self.save_prefs_now();
        self.sync_translator_status_bridge();
        cx.notify();
    }

    /// Toggle opt-in automatic on-demand download of upstream Zotero translators (AGPL-3.0).
    /// Persists immediately via `save_prefs_now()`. When toggled ON with zero installed
    /// translators and no sync in progress, triggers an immediate background sync.
    pub fn set_auto_download_zotero_translators(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.auto_download_zotero_translators == enabled {
            return;
        }
        self.auto_download_zotero_translators = enabled;
        self.save_prefs_now();
        self.sync_translator_status_bridge();
        if enabled && self.translators.count() == 0 && !self.translator_sync_busy {
            self.sync_optional_zotero_translators(cx);
        } else {
            cx.notify();
        }
    }

    /// Triggered after a saved web URL falls back to sparse generic `webpage` metadata.
    ///
    /// When no Zotero translators are installed yet:
    /// - If `auto_download_zotero_translators` is opted in (`true`) and no sync is running,
    ///   starts a background translator download and shows an info toast.
    /// - Otherwise, shows a single non-intrusive session hint toast pointing to Settings > Plugins.
    pub(crate) fn handle_sparse_webpage_saved(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.translators.count() > 0 {
                return;
            }
            if self.auto_download_zotero_translators {
                if !self.translator_sync_busy {
                    self.toast(
                        "Downloading optional Zotero translators…",
                        None,
                        ToastKind::Info,
                        cx,
                    );
                    self.sync_optional_zotero_translators(cx);
                }
            } else if !self.translator_hint_shown {
                self.translator_hint_shown = true;
                self.toast(
                    "Saved as basic webpage — enable optional Zotero translators in Settings > Plugins for richer metadata on sites like this",
                    None,
                    ToastKind::Info,
                    cx,
                );
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
        }
    }

    /// Download or refresh optional upstream Zotero translators (`zotero/translators`, AGPL-3.0)
    /// into Zinc's per-user data directory and reload the live `TranslatorCatalog` in place.
    pub fn sync_optional_zotero_translators(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.translator_sync_busy {
                return;
            }
            self.translator_sync_busy = true;
            self.translator_sync_error = None;
            self.sync_translator_status_bridge();
            cx.notify();

            let base_dir = zn_wasm_runtime::default_user_translators_base_dir();
            let source_url = zn_wasm_runtime::DEFAULT_ZOTERO_TRANSLATORS_TARBALL_URL.to_owned();
            let min_translators = zn_wasm_runtime::DEFAULT_MIN_TRANSLATORS_FOR_SYNC;

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let synced = zn_wasm_runtime::sync_zotero_translators(
                            &base_dir,
                            &source_url,
                            min_translators,
                        )?;
                        let catalog = TranslatorCatalog::from_dir(&synced.dir);
                        Ok::<_, anyhow::Error>((synced, catalog))
                    })
                    .await;

                let _ = this.update(cx, |st, cx| {
                    st.translator_sync_busy = false;
                    match res {
                        Ok((synced, catalog)) => {
                            st.translators = catalog;
                            st.service_status.translator_count = synced.count;
                            st.translator_sync_error = None;
                            let detail = match &synced.commit {
                                Some(sha) => format!(
                                    "{} web translators synced ({})",
                                    synced.web_count,
                                    &sha[..sha.len().min(7)]
                                ),
                                None => format!("{} web translators synced", synced.web_count),
                            };
                            st.toast(
                                format!("Synced {} Zotero translators", synced.count),
                                Some(detail),
                                ToastKind::Success,
                                cx,
                            );
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            st.translator_sync_error = Some(msg.clone());
                            st.toast(
                                "Translator sync failed",
                                Some(msg),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                    st.sync_translator_status_bridge();
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.toast(
                "Zotero translator sync is only available in Zinc Desktop",
                None,
                ToastKind::Info,
                cx,
            );
        }
    }

    /// Remove user-synced optional Zotero translators from `<data_dir>/translators` and refresh
    /// the live catalog so Zinc falls back to its built-in Apache-2.0 Rust extractor.
    pub fn remove_optional_zotero_translators(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.translator_sync_busy {
                return;
            }
            let base_dir = zn_wasm_runtime::default_user_translators_base_dir();
            match zn_wasm_runtime::remove_synced_translators(&base_dir) {
                Ok(removed) => {
                    self.translators = TranslatorCatalog::discover_background();
                    self.service_status.translator_count = self.translators.count();
                    self.translator_sync_error = None;
                    self.sync_translator_status_bridge();
                    if removed {
                        self.toast(
                            "Removed synced Zotero translators",
                            Some("URL capture now uses Zinc's built-in Rust extractor and any installed WASM plugins.".into()),
                            ToastKind::Info,
                            cx,
                        );
                    }
                    cx.notify();
                }
                Err(err) => {
                    let msg = err.to_string();
                    self.translator_sync_error = Some(msg.clone());
                    self.toast("Could not remove translators", Some(msg), ToastKind::Error, cx);
                    cx.notify();
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
        }
    }

    /// Change a shortcut and save it. `replace` lets the new keys take over from another command
    /// that already uses them. Returns the command that lost its keys, if any.
    pub fn set_shortcut(
        &mut self,
        id: &str,
        chord: &Chord,
        replace: bool,
        cx: &mut Context<Self>,
    ) -> Result<Option<&'static CommandDef>, ShortcutError> {
        let lost = self.shortcuts.assign(id, chord, replace)?;
        self.shortcuts_changed(cx);
        Ok(lost)
    }

    /// Put one command back to its default keys. Returns commands that lost keys because of it.
    pub fn reset_shortcut(&mut self, id: &str, cx: &mut Context<Self>) -> Vec<&'static CommandDef> {
        let displaced = self.shortcuts.reset(id);
        self.shortcuts_changed(cx);
        displaced
    }

    pub fn reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcuts.reset_all();
        self.shortcuts_changed(cx);
    }

    fn shortcuts_changed(&mut self, cx: &mut Context<Self>) {
        self.shortcuts_revision = self.shortcuts_revision.wrapping_add(1);
        self.save_prefs_now();
        cx.notify();
    }

    /// Show a temporary toast; errors remain visible a little longer.
    pub fn toast(
        &mut self,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        self.push_toast(id, title.into(), desc, kind);
        if let Some(secs) = kind.auto_hide_secs() {
            self.schedule_toast_hide(id, secs, cx);
        }
        cx.notify();
    }

    /// Show an update in the tray until dismissed or replaced by a newer update.
    pub fn update_notification(
        &mut self,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        cx: &mut Context<Self>,
    ) {
        self.update_notification_with_phase(title, desc, kind, None, cx);
    }

    /// Show an update notification with optional lifecycle phase driving action buttons in both
    /// the live toast and the notification tray.
    pub fn update_notification_with_phase(
        &mut self,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        phase: Option<UpdateNotificationPhase>,
        cx: &mut Context<Self>,
    ) {
        let mut old: Vec<u64> = self
            .notifications
            .iter()
            .filter(|n| n.is_update)
            .map(|n| n.id)
            .collect();
        for t in &self.toasts {
            if t.update_phase.is_some() && !old.contains(&t.id) {
                old.push(t.id);
            }
        }
        for id in old {
            self.dismiss_notification(id, cx);
        }
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        let title = title.into();
        let hide_secs = match &phase {
            Some(
                UpdateNotificationPhase::Available { .. }
                | UpdateNotificationPhase::ReadyToRestart { .. },
            ) => Some(TOAST_UPDATE_AUTO_HIDE_SECS),
            Some(UpdateNotificationPhase::Downloading { .. }) => Some(TOAST_PROGRESS_AUTO_HIDE_SECS),
            None => kind.auto_hide_secs(),
        };
        self.push_toast_with_phase(id, title.clone(), desc.clone(), kind, phase.clone());
        if let Some(secs) = hide_secs {
            self.schedule_toast_hide(id, secs, cx);
        }
        self.record_notification_with_phase(id, title, desc, kind, true, phase);
        cx.notify();
    }

    /// Update download progress in place on any live update toast and tray entry without bumping
    /// unread counts or creating duplicate entries.
    pub fn set_update_notification_progress(
        &mut self,
        version: &str,
        received: u64,
        total: u64,
        cx: &mut Context<Self>,
    ) {
        let new_phase = UpdateNotificationPhase::Downloading {
            version: version.to_owned(),
            received,
            total,
        };
        let desc = if total > 0 {
            let pct = ((received.min(total) as f64 / total as f64) * 100.0).round() as u32;
            format!("Downloading update… {pct}%")
        } else {
            "Downloading update…".to_owned()
        };
        let mut changed = false;
        let mut refreshed_toasts = Vec::new();
        for entry in &mut self.notifications {
            if entry.is_update {
                entry.update_phase = Some(new_phase.clone());
                entry.description = Some(desc.clone());
                changed = true;
            }
        }
        for toast in &mut self.toasts {
            if toast.update_phase.is_some() {
                toast.update_phase = Some(new_phase.clone());
                toast.description = Some(desc.clone());
                refreshed_toasts.push(toast.id);
                changed = true;
            }
        }
        for id in refreshed_toasts {
            self.schedule_toast_hide(id, TOAST_PROGRESS_AUTO_HIDE_SECS, cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// Handle clicking an action button on an update toast or notification tray entry.
    pub fn trigger_update_notification_action(
        &mut self,
        id: u64,
        action: PendingUpdateNotificationAction,
        cx: &mut Context<Self>,
    ) {
        let version = self
            .notifications
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.update_phase.as_ref())
            .or_else(|| {
                self.toasts
                    .iter()
                    .find(|t| t.id == id)
                    .and_then(|t| t.update_phase.as_ref())
            })
            .map(|phase| match phase {
                UpdateNotificationPhase::Available { version, .. }
                | UpdateNotificationPhase::Downloading { version, .. }
                | UpdateNotificationPhase::ReadyToRestart { version, .. } => version.clone(),
            });

        match action {
            PendingUpdateNotificationAction::IgnoreForNow => {
                if let Some(ver) = version {
                    self.ignored_update_version = Some(ver);
                }
                let mut remove_ids = vec![id];
                for n in &self.notifications {
                    if n.is_update && !remove_ids.contains(&n.id) {
                        remove_ids.push(n.id);
                    }
                }
                for t in &self.toasts {
                    if t.update_phase.is_some() && !remove_ids.contains(&t.id) {
                        remove_ids.push(t.id);
                    }
                }
                for rm_id in remove_ids {
                    self.dismiss_notification(rm_id, cx);
                }
                self.pending_update_action = Some(PendingUpdateNotificationAction::IgnoreForNow);
            }
            PendingUpdateNotificationAction::Download => {
                self.pending_update_action = Some(PendingUpdateNotificationAction::Download);
            }
            PendingUpdateNotificationAction::RestartToUpdate => {
                self.notification_tray_open = false;
                self.dismiss_toast(id, cx);
                self.pending_update_action =
                    Some(PendingUpdateNotificationAction::RestartToUpdate);
            }
            PendingUpdateNotificationAction::OpenUpdatesSettings => {
                self.dismiss_toast(id, cx);
                self.notification_tray_open = false;
                self.open_settings(Some("updates"), cx);
            }
        }
        cx.notify();
    }

    /// Update a toast in place (progress), keeping one tray entry and restarting its timer.
    /// A non-error toast therefore lives `TOAST_PROGRESS_AUTO_HIDE_SECS` past its last update.
    pub fn upsert_toast(
        &mut self,
        id: Option<u64>,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        cx: &mut Context<Self>,
    ) -> u64 {
        let title = title.into();
        if let Some(existing_id) = id {
            if let Some(t) = self.toasts.iter_mut().find(|t| t.id == existing_id) {
                t.title = title;
                t.description = desc;
                t.kind = kind;
                self.mirror_notification(existing_id);
                if kind.auto_hide_secs().is_some() {
                    self.schedule_toast_hide(existing_id, TOAST_PROGRESS_AUTO_HIDE_SECS, cx);
                }
                cx.notify();
                return existing_id;
            }
        }
        let new_id = if let Some(existing_id) = id.filter(|id| self.notifications.iter().any(|n| n.id == *id)) {
            existing_id
        } else {
            let new_id = self.next_toast_id;
            self.next_toast_id += 1;
            self.record_notification(new_id, title.clone(), desc.clone(), kind, false);
            new_id
        };
        self.push_toast(new_id, title, desc, kind);
        self.mirror_notification(new_id);
        if kind.auto_hide_secs().is_some() {
            self.schedule_toast_hide(new_id, TOAST_PROGRESS_AUTO_HIDE_SECS, cx);
        }
        cx.notify();
        new_id
    }

    pub fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.plugin_toast_dismissed(id, cx);
        self.toasts.retain(|t| t.id != id);
        cx.notify();
    }

    /// Toasts the overlay draws, oldest first: the newest `TOAST_VISIBLE_LIMIT` still on screen.
    /// Older ones stay in the tray only.
    pub fn visible_toasts(&self) -> &[ToastMessage] {
        let start = self.toasts.len().saturating_sub(TOAST_VISIBLE_LIMIT);
        &self.toasts[start..]
    }

    /// Put a temporary toast on screen, dropping the oldest once the stack is full.
    fn push_toast(&mut self, id: u64, title: String, desc: Option<String>, kind: ToastKind) {
        self.push_toast_with_phase(id, title, desc, kind, None);
    }

    fn push_toast_with_phase(
        &mut self,
        id: u64,
        title: String,
        desc: Option<String>,
        kind: ToastKind,
        update_phase: Option<UpdateNotificationPhase>,
    ) {
        self.toasts.push(ToastMessage {
            id,
            title,
            description: desc,
            kind,
            update_phase,
            hide_token: 0,
        });
        if self.toasts.len() > TOAST_HISTORY_LIMIT {
            self.toasts.remove(0);
        }
    }

    /// Add a notification (newest first, capped) and count it unread unless the tray is open.
    fn record_notification(
        &mut self,
        id: u64,
        title: String,
        desc: Option<String>,
        kind: ToastKind,
        is_update: bool,
    ) {
        self.record_notification_with_phase(id, title, desc, kind, is_update, None);
    }

    fn record_notification_with_phase(
        &mut self,
        id: u64,
        title: String,
        desc: Option<String>,
        kind: ToastKind,
        is_update: bool,
        update_phase: Option<UpdateNotificationPhase>,
    ) {
        let unread = !self.notification_tray_open;
        self.notifications.insert(
            0,
            NotificationEntry {
                id,
                is_update,
                title,
                description: desc,
                kind,
                update_phase,
                created_at_ms: notifications_now_ms(),
                unread,
            },
        );
        self.notifications.truncate(TOAST_HISTORY_LIMIT);
        self.refresh_unread_count();
    }

    /// Copy the toast's current text into its tray entry, without adding a second entry.
    fn mirror_notification(&mut self, id: u64) {
        let Some(toast) = self.toasts.iter().find(|t| t.id == id) else {
            return;
        };
        let (title, desc, kind) = (toast.title.clone(), toast.description.clone(), toast.kind);
        if let Some(entry) = self.notifications.iter_mut().find(|n| n.id == id) {
            entry.title = title;
            entry.description = desc;
            entry.kind = kind;
        }
    }

    fn refresh_unread_count(&mut self) {
        self.unread_notifications = self.notifications.iter().filter(|n| n.unread).count();
    }

    pub fn open_notification_tray(&mut self, cx: &mut Context<Self>) {
        self.notification_tray_open = true;
        self.mark_notifications_read();
        cx.notify();
    }

    pub fn close_notification_tray(&mut self, cx: &mut Context<Self>) {
        if self.notification_tray_open {
            self.notification_tray_open = false;
            cx.notify();
        }
    }

    pub fn toggle_notification_tray(&mut self, cx: &mut Context<Self>) {
        if self.notification_tray_open {
            self.close_notification_tray(cx);
        } else {
            self.open_notification_tray(cx);
        }
    }

    /// Opening the tray clears the badge.
    pub fn mark_notifications_read(&mut self) {
        for entry in &mut self.notifications {
            entry.unread = false;
        }
        self.unread_notifications = 0;
    }

    /// Drop one notification from the tray and its toast from the screen.
    pub fn dismiss_notification(&mut self, id: u64, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.plugin_toast_dismissed(id, cx);
        self.notifications.retain(|n| n.id != id);
        self.toasts.retain(|t| t.id != id);
        self.refresh_unread_count();
        cx.notify();
    }

    /// Clear the tray history and the toasts still on screen.
    pub fn clear_notifications(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        for id in self.toasts.iter().map(|toast| toast.id).collect::<Vec<_>>() {
            self.plugin_toast_dismissed(id, cx);
        }
        self.notifications.clear();
        self.toasts.clear();
        self.unread_notifications = 0;
        cx.notify();
    }

    /// Hide toast `id` after `secs` unless a newer call for it replaces this timer.
    fn schedule_toast_hide(&mut self, id: u64, secs: u64, cx: &mut Context<Self>) {
        self.next_toast_hide_token = self.next_toast_hide_token.wrapping_add(1);
        let token = self.next_toast_hide_token;
        let Some(toast) = self.toasts.iter_mut().find(|t| t.id == id) else {
            return;
        };
        toast.hide_token = token;
        let delay = Duration::from_millis(secs.saturating_mul(1000));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |st, cx| {
                let current = st
                    .toasts
                    .iter()
                    .any(|t| t.id == id && t.hide_token == token);
                if !current {
                    return;
                }
                st.toasts.retain(|t| t.id != id);
                #[cfg(not(target_arch = "wasm32"))]
                st.plugin_toast_expired(id);
                cx.notify();
            });
        })
        .detach();
    }

    /// Minimal first-paint load: fetches libraries, collections, saved searches, tag colors,
    /// and the first 60 visible items without blocking on full tag enumeration (36k+ tags)
    /// or group-bucket aggregation.
    #[cfg(not(target_arch = "wasm32"))]
    fn reload_fast_first_paint_sync(&mut self) {
        let _span = TraceSpan::start("first_paint_query", "")
            .with_slow_warn(Duration::from_millis(50));
        {
            let _sidebar_span = TraceSpan::start("initial_sidebar_counts", "")
                .with_slow_warn(Duration::from_millis(50));
            self.libraries = list_libraries(&*self.db, false).unwrap_or_default();
            self.collections =
                list_collections_without_counts(&*self.db, self.library_id).unwrap_or_default();
            if self
                .collection_styles
                .sync_stamps(&self.collections, zn_ops::maintenance::now_ms())
            {
                let _ = self.collection_styles.save_atomic();
            }
            let db_searches: Vec<SavedSearchDef> = list_saved_searches(&*self.db)
                .unwrap_or_default()
                .into_iter()
                .map(saved_search_from_db)
                .collect();
            self.saved_search_defs = db_searches;
            self.saved_searches = self
                .saved_search_defs
                .iter()
                .map(|s| SavedSearchInfo {
                    key: s.key.clone(),
                    name: s.name.clone(),
                })
                .collect();
        }
        {
            let _tags_span = TraceSpan::start("initial_tags_collections", "")
                .with_slow_warn(Duration::from_millis(50));
            self.tag_colors = get_tag_colors(&*self.db)
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c.name.clone(), c))
                .collect();
        }

        {
            let _items_span = TraceSpan::start("initial_items_fast", "")
                .with_slow_warn(Duration::from_millis(50));
            let opts = self.build_list_options(60, 0);
            if let Ok(list) = list_items(&*self.db, &opts) {
                self.total_items = list.total;
                self.items = list.items;
                self.groups = compute_groups_from_items(&self.items, self.group_by);
                self.bump_items_revision();
            }
        }
        self.duplicates_loaded = false;
    }

    pub fn reload_all_sync(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.reload_generation = self.reload_generation.wrapping_add(1);
        }
        self.libraries = list_libraries(&*self.db, false).unwrap_or_default();
        self.collections = list_collections(&*self.db, self.library_id).unwrap_or_default();
        if self
            .collection_styles
            .sync_stamps(&self.collections, zn_ops::maintenance::now_ms())
        {
            let _ = self.collection_styles.save_atomic();
        }
        let db_searches: Vec<SavedSearchDef> = list_saved_searches(&*self.db)
            .unwrap_or_default()
            .into_iter()
            .map(saved_search_from_db)
            .collect();
        // Preserve any in-memory-only fallback defs whose keys aren't in SQLite yet
        let db_keys: HashSet<String> = db_searches.iter().map(|s| s.key.clone()).collect();
        let mut merged = db_searches;
        for existing in &self.saved_search_defs {
            if !db_keys.contains(&existing.key) && existing.key.starts_with("MEM") {
                merged.push(existing.clone());
            }
        }
        self.saved_search_defs = merged;
        self.saved_searches = self
            .saved_search_defs
            .iter()
            .map(|s| SavedSearchInfo {
                key: s.key.clone(),
                name: s.name.clone(),
            })
            .collect();
        if self.tags_section_open || self.tags_loaded {
            (self.tags, self.auto_only_tags) =
                tag_visibility::list_tags_with_automatic(&*self.db, self.library_id);
            self.tags_loaded = true;
            self.tags_loading = false;
            self.tags_library_id = Some(self.library_id);
        } else {
            self.tags.clear();
            self.auto_only_tags.clear();
            self.tags_loaded = false;
            self.tags_loading = false;
            self.tags_library_id = None;
        }
        self.tag_colors = get_tag_colors(&*self.db)
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.name.clone(), c))
            .collect();
        let duplicates_active = matches!(self.view, LibraryView::Duplicates)
            || matches!(self.open_dialog, Some(ActiveDialog::DuplicateMerge));
        if duplicates_active {
            self.refresh_duplicates();
        } else {
            self.duplicates_loaded = false;
        }
        self.reload_items_sync();
    }

    /// Reload libraries, collections, saved searches, tags (if open), duplicates (if active),
    /// items, and selected item detail off the UI thread for file-backed libraries so background
    /// sync completion never stalls painting. Falls back to synchronous reload for in-memory,
    /// demo, and browser libraries.
    pub fn reload_all_async(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_arch = "wasm32")]
        {
            self.reload_all_sync();
            self.load_selected_detail_sync();
            self.spawn_wasm_hydration_if_needed(cx);
            cx.notify();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.background_reads_ok() {
                self.reload_all_sync();
                self.load_selected_detail_sync();
                cx.notify();
                return;
            }
            self.reload_generation = self.reload_generation.wrapping_add(1);
            let generation = self.reload_generation;
            let db_path = self.db_path.clone();
            let library_id = self.library_id;
            let want_tags = self.tags_section_open || self.tags_loaded;
            let want_duplicates = matches!(self.view, LibraryView::Duplicates)
                || matches!(self.open_dialog, Some(ActiveDialog::DuplicateMerge));
            if want_duplicates {
                self.duplicates_loading = true;
            }
            let query = self.items_query();
            let primary_selected = self.primary_selected.clone();
            // The list may be queried again (view switch, search, sort) or edited in place while
            // this load runs. Its rows are then older than what is on screen.
            let list_state = (self.search_generation, self.items_revision);

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        let ro_db = RusqliteBackend::open_readonly(&db_path).ok()?;
                        let libraries = list_libraries(&ro_db, false).unwrap_or_default();
                        let collections = list_collections(&ro_db, library_id).unwrap_or_default();
                        let db_searches: Vec<SavedSearchDef> = list_saved_searches(&ro_db)
                            .unwrap_or_default()
                            .into_iter()
                            .map(saved_search_from_db)
                            .collect();
                        let tags = want_tags
                            .then(|| tag_visibility::list_tags_with_automatic(&ro_db, library_id));
                        let tag_colors: HashMap<String, TagColor> = get_tag_colors(&ro_db)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|c| (c.name.clone(), c))
                            .collect();
                        let duplicate_groups = want_duplicates.then(|| {
                            zn_services::detect_duplicate_sets(&ro_db, Some(library_id))
                                .unwrap_or_default()
                                .into_iter()
                                .map(|d| DuplicateGroupUi {
                                    id: d.id,
                                    keys: d.keys,
                                    title: d.title,
                                    reason: d.reason,
                                })
                                .collect::<Vec<_>>()
                        });
                        let items_result = filter_query::run_items_query(&ro_db, query);
                        let selected_detail = primary_selected
                            .as_deref()
                            .and_then(|key| get_item_detail(&ro_db, key).ok().flatten());
                        Some((
                            db_path,
                            library_id,
                            libraries,
                            collections,
                            db_searches,
                            tags,
                            tag_colors,
                            duplicate_groups,
                            items_result,
                            primary_selected,
                            selected_detail,
                        ))
                    })
                    .await;

                let Some((
                    db_path,
                    library_id,
                    libraries,
                    collections,
                    db_searches,
                    tags,
                    tag_colors,
                    duplicate_groups,
                    items_result,
                    primary_selected,
                    selected_detail,
                )) = loaded
                else {
                    let _ = this.update(cx, |st, cx| {
                        if st.reload_generation != generation {
                            return;
                        }
                        st.search_pending = false;
                        st.duplicates_loading = false;
                        st.select_first_after_query = false;
                        st.reload_all_sync();
                        st.load_selected_detail_sync();
                        cx.notify();
                    });
                    return;
                };

                let _ = this.update(cx, |st, cx| {
                    if st.reload_generation != generation || st.db_path != db_path {
                        return;
                    }
                    st.libraries = libraries;
                    if st.library_id == library_id {
                        st.collections = collections;
                        if st
                            .collection_styles
                            .sync_stamps(&st.collections, zn_ops::maintenance::now_ms())
                        {
                            let _ = st.collection_styles.save_atomic();
                        }
                    }
                    let db_keys: HashSet<String> =
                        db_searches.iter().map(|s| s.key.clone()).collect();
                    let mut merged = db_searches;
                    for existing in &st.saved_search_defs {
                        if !db_keys.contains(&existing.key) && existing.key.starts_with("MEM") {
                            merged.push(existing.clone());
                        }
                    }
                    st.saved_search_defs = merged;
                    st.saved_searches = st
                        .saved_search_defs
                        .iter()
                        .map(|s| SavedSearchInfo {
                            key: s.key.clone(),
                            name: s.name.clone(),
                        })
                        .collect();
                    st.tag_colors = tag_colors;
                    if st.library_id == library_id {
                        if let Some((tags, auto_only)) = tags {
                            st.tags = tags;
                            st.auto_only_tags = auto_only;
                            st.tags_loaded = true;
                            st.tags_loading = false;
                            st.tags_library_id = Some(library_id);
                        } else if !(st.tags_section_open || st.tags_loaded) {
                            st.tags.clear();
                            st.auto_only_tags.clear();
                            st.tags_loaded = false;
                            st.tags_loading = false;
                            st.tags_library_id = None;
                        }
                        if let Some(groups) = duplicate_groups {
                            st.duplicates_generation = st.duplicates_generation.wrapping_add(1);
                            st.duplicates_loading = false;
                            st.duplicate_count = groups.len() as i64;
                            st.duplicate_groups = groups;
                            st.duplicates_loaded = true;
                            st.duplicates_library_id = Some(library_id);
                        } else {
                            st.duplicates_loading = false;
                            st.duplicates_loaded = false;
                        }
                        if (st.search_generation, st.items_revision) == list_state {
                            let selecting_first = st.select_first_after_query;
                            st.apply_items_result(items_result);
                            st.bump_items_revision();
                            if !selecting_first {
                                if st.primary_selected == primary_selected {
                                    st.selected_detail = selected_detail;
                                } else {
                                    st.load_selected_detail_sync();
                                }
                            }
                        } else {
                            // Keep the sidebar data; query the list again for what it shows now.
                            st.reload_items_async_or_sync(cx);
                            if !st.select_first_after_query {
                                st.load_selected_detail_sync();
                            }
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Refresh the sidebar, the list and the open item after a write the user made. In the app
    /// the open item is read at once and the rest off the UI thread; headless states reload in
    /// place.
    pub(super) fn reload_after_write(&mut self, cx: &mut Context<Self>) {
        if cfg!(target_arch = "wasm32") || self.async_ui_ops_ok() {
            self.load_selected_detail_sync();
            self.reload_all_async(cx);
        } else {
            self.reload_all_sync();
            self.load_selected_detail_sync();
        }
        cx.notify();
    }

    /// Opens or closes the sidebar Tags section, triggering a lazy on-demand tag load
    /// only when the user opens it (never at startup).
    pub fn set_tags_section_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.tags_section_open = open;
        self.save_prefs_now();
        if open {
            self.ensure_tags_loaded_async();
        }
        cx.notify();
    }

    /// Loads tags strictly on demand when the Tags section is opened.
    /// Uses a 1-shot background read-only SQLite thread for disk libraries so expanding
    /// Tags never freezes the UI thread even on 36k+ tag libraries.
    pub fn ensure_tags_loaded_async(&mut self) {
        if self.tags_loaded && self.tags_library_id == Some(self.library_id) {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            (self.tags, self.auto_only_tags) =
                tag_visibility::list_tags_with_automatic(&*self.db, self.library_id);
            self.tags_loaded = true;
            self.tags_loading = false;
            self.tags_library_id = Some(self.library_id);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.tags_loading && self.bg_tags_rx.is_some() {
                return;
            }
            if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
                (self.tags, self.auto_only_tags) =
                    tag_visibility::list_tags_with_automatic(&*self.db, self.library_id);
                self.tags_loaded = true;
                self.tags_loading = false;
                self.tags_library_id = Some(self.library_id);
                return;
            }
            let db_path = self.db_path.clone();
            let lib_id = self.library_id;
            let (tx, rx) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("zn-bg-tags".into())
                .spawn(move || {
                    let _span = TraceSpan::start("on_demand_tags", "");
                    let Ok(ro_db) = RusqliteBackend::open_readonly(&db_path) else {
                        return;
                    };
                    if let Ok(tags) = list_tags(&ro_db, lib_id) {
                        let auto_only = tag_visibility::automatic_only_tags(&ro_db, lib_id, &tags);
                        let _ = tx.send((lib_id, tags, auto_only));
                    }
                });
            if spawned.is_ok() {
                self.tags_loading = true;
                self.bg_tags_rx = Some(rx);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn drain_bg_tags(&mut self) -> bool {
        let Some(rx) = self.bg_tags_rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok((lib_id, tags, auto_only)) => {
                self.bg_tags_rx = None;
                self.tags_loading = false;
                if lib_id == self.library_id {
                    let count = tags.len();
                    self.tags = tags;
                    self.auto_only_tags = auto_only;
                    self.tags_loaded = true;
                    self.tags_library_id = Some(lib_id);
                    trace_mark("on_demand_tags_ready", &format!("count={count}"));
                    return true;
                }
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.bg_tags_rx = None;
                self.tags_loading = false;
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    /// Synchronously recomputes duplicate groups and updates `duplicate_count` / `duplicate_groups`.
    pub fn refresh_duplicates(&mut self) {
        let _span = TraceSpan::start("on_demand_duplicates", "");
        self.duplicates_generation = self.duplicates_generation.wrapping_add(1);
        self.duplicates_loading = false;
        let dup_sets = zn_services::detect_duplicate_sets(&*self.db, Some(self.library_id))
            .unwrap_or_default();
        self.duplicate_count = dup_sets.len() as i64;
        self.duplicate_groups = dup_sets
            .into_iter()
            .map(|d| DuplicateGroupUi {
                id: d.id,
                keys: d.keys,
                title: d.title,
                reason: d.reason,
            })
            .collect();
        self.duplicates_loaded = true;
        self.duplicates_library_id = Some(self.library_id);
        trace_mark(
            "on_demand_duplicates_ready",
            &format!("count={}", self.duplicate_count),
        );
    }

    /// Recomputes duplicate groups off the UI thread on file-backed desktop libraries,
    /// falling back to synchronous [`Self::refresh_duplicates`] on `:memory:`, demo, and browser
    /// libraries.
    pub fn refresh_duplicates_async(&mut self, cx: &mut Context<Self>) {
        if !self.async_ui_ops_ok() {
            self.refresh_duplicates();
            cx.notify();
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.duplicates_generation = self.duplicates_generation.wrapping_add(1);
            let generation = self.duplicates_generation;
            let db_path = self.db_path.clone();
            let library_id = self.library_id;
            self.duplicates_loading = true;
            self.duplicates_library_id = Some(library_id);
            cx.notify();

            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        let _span = TraceSpan::start("on_demand_duplicates_async", "");
                        let ro_db = RusqliteBackend::open_readonly(&db_path).ok()?;
                        let dup_sets =
                            zn_services::detect_duplicate_sets(&ro_db, Some(library_id))
                                .unwrap_or_default();
                        let groups: Vec<DuplicateGroupUi> = dup_sets
                            .into_iter()
                            .map(|d| DuplicateGroupUi {
                                id: d.id,
                                keys: d.keys,
                                title: d.title,
                                reason: d.reason,
                            })
                            .collect();
                        Some((db_path, library_id, groups))
                    })
                    .await;

                let _ = this.update(cx, |st, cx| {
                    if st.duplicates_generation != generation {
                        return;
                    }
                    st.duplicates_loading = false;
                    if let Some((db_path, library_id, groups)) = loaded
                        && st.db_path == db_path
                        && st.library_id == library_id
                    {
                        st.duplicate_count = groups.len() as i64;
                        st.duplicate_groups = groups;
                        st.duplicates_loaded = true;
                        st.duplicates_library_id = Some(library_id);
                        trace_mark(
                            "on_demand_duplicates_ready",
                            &format!("count={}", st.duplicate_count),
                        );
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Ensures duplicate groups are populated for the current library strictly on demand
    /// (called only when the user opens Duplicates or Duplicate Merge).
    pub fn ensure_duplicates_loaded(&mut self) {
        if !self.duplicates_loaded || self.duplicates_library_id != Some(self.library_id) {
            self.refresh_duplicates();
        }
    }

    /// Non-blocking variant of [`Self::ensure_duplicates_loaded`] for interactive UI entry points.
    pub fn ensure_duplicates_loaded_async(&mut self, cx: &mut Context<Self>) {
        if self.duplicates_loaded && self.duplicates_library_id == Some(self.library_id) {
            return;
        }
        if self.duplicates_loading && self.duplicates_library_id == Some(self.library_id) {
            return;
        }
        self.refresh_duplicates_async(cx);
    }

    /// Returns true while any one-shot startup or on-demand background task is still running.
    pub fn has_pending_startup_work(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.bg_hydrate_rx.is_some()
                || self.bg_services_rx.is_some()
                || self.bg_tags_rx.is_some()
                || !self.translators.is_ready()
        }
        #[cfg(target_arch = "wasm32")]
        {
            !self.translators.is_ready()
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_background_services(&mut self) {
        let db_path = self.db_path.clone();
        let is_demo = self.is_demo;
        let attachments_base_dir = self.attachments_base_dir.clone();
        let cite_runtime = Arc::clone(&self.cite_runtime);
        let initial_theme_json = self.build_theme_tokens().to_extension_theme_json();
        let db_self_write_state = self.services.share_db_self_write_state();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("zn-bg-services".into())
            .spawn(move || {
                let _span = TraceSpan::start("bg_services", "");
                cite_runtime.ensure_disk_styles_loaded();
                let mut ph = PluginHostRuntime::discover();
                ph.set_host_context(build_plugin_host_context(
                    &db_path,
                    is_demo,
                    attachments_base_dir.as_deref(),
                    Arc::clone(&cite_runtime),
                ));
                let _ = ph.start_enabled_plugins();
                // File types that plugins open in the reader (DjVu, ...), kept current from now on.
                ph.publish_document_formats();
                let plugin_host = Arc::new(Mutex::new(ph));
                let mut services = ServicesManager::new();
                services.attach_db_self_write_state(db_self_write_state);
                services
                    .set_plugin_mcp_bridge(Some(make_plugin_mcp_bridge(Arc::clone(&plugin_host))));
                services.set_cite_runtime(Arc::clone(&cite_runtime));
                services.set_ui_theme(initial_theme_json);
                let connector_db = if is_demo { None } else { Some(db_path.clone()) };
                let _ = services.start_default(connector_db);
                if !is_demo && !db_path.trim().is_empty() && db_path != ":memory:" {
                    services.start_db_watcher(&db_path);
                }
                let _ = tx.send(BgServicesReady {
                    plugin_host,
                    services,
                });
            });
        if spawned.is_ok() {
            self.bg_services_rx = Some(rx);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Stop the running background load (if any); its results would be for a view that is gone.
    #[cfg(not(target_arch = "wasm32"))]
    fn cancel_background_hydration(&mut self) {
        if let Some(flag) = self.bg_hydrate_cancel.take() {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_background_hydration(&mut self) {
        use std::sync::atomic::{AtomicBool, Ordering};
        if self.is_demo || self.db_path.trim().is_empty() || self.db_path == ":memory:" {
            return;
        }
        // A newer load supersedes any load still running.
        self.cancel_background_hydration();
        self.bg_hydrate_batches = 0;
        let db_path = self.db_path.clone();
        let lib_id = self.library_id;
        let boot_gen = self.boot_generation;
        let mut list_opts = self.build_list_options(ITEM_PAGE_SIZE, 0);
        let group_by_key = self.group_by.api_key();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_for_thread = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("zn-bg-hydrate".into())
            .spawn(move || {
                let cancelled = || cancel_for_thread.load(Ordering::Relaxed);
                if cancelled() {
                    return;
                }
                let Ok(ro_db) = RusqliteBackend::open_readonly(&db_path) else {
                    return;
                };

                {
                    let _span = TraceSpan::start("bg_collections_counts", "");
                    if let Ok(collections) = list_collections(&ro_db, lib_id) {
                        if cancelled()
                            || tx
                                .send(BgHydrateMsg::Collections {
                                    library_id: lib_id,
                                    boot_gen,
                                    collections,
                                })
                                .is_err()
                        {
                            return;
                        }
                    }
                }

                // Hydrate the current view in two phases: a quick 500-item near-viewport buffer so
                // an immediate flick scroll has rows right after first paint, then coalesced
                // large batches (`BG_HYDRATE_BATCH_ITEMS`) read in 1,000-row SQL pages so a 12k+
                // library triggers 1-2 UI list rebuilds instead of 13 consecutive rebuild stalls.
                // Exact group buckets go first so grouped lists show correct counts from the start
                // (tags & duplicates stay lazy until opened).
                let _span = TraceSpan::start("bg_items_groups", "");
                if let Some(by) = group_by_key {
                    let groups = list_item_groups(&ro_db, by, list_opts.dir.as_deref(), &list_opts)
                        .map(|g| g.groups)
                        .unwrap_or_default();
                    if cancelled()
                        || tx
                            .send(BgHydrateMsg::Groups {
                                library_id: lib_id,
                                boot_gen,
                                groups,
                            })
                            .is_err()
                    {
                        return;
                    }
                }
                let mut offset = 0i64;
                let mut first_batch = true;
                let mut batch_offset = 0usize;
                let mut batch: Vec<ItemSummary> = Vec::new();
                let mut last_total = 0i64;
                loop {
                    if cancelled() {
                        return;
                    }
                    list_opts.limit = Some(if first_batch {
                        BG_HYDRATE_FIRST_BATCH_ITEMS
                    } else {
                        ITEM_PAGE_SIZE
                    });
                    list_opts.offset = Some(offset);
                    let page = match list_items(&ro_db, &list_opts) {
                        Ok(p) => p,
                        Err(_) if offset > 0 => {
                            if !batch.is_empty() && !cancelled() {
                                let _ = tx.send(BgHydrateMsg::Page {
                                    library_id: lib_id,
                                    boot_gen,
                                    offset: batch_offset,
                                    items: std::mem::take(&mut batch),
                                    total: last_total,
                                });
                            }
                            return;
                        }
                        Err(_) => return,
                    };
                    if cancelled() {
                        return;
                    }
                    let total = page.total;
                    last_total = total;
                    let n = page.items.len() as i64;
                    if first_batch {
                        first_batch = false;
                        if tx
                            .send(BgHydrateMsg::Page {
                                library_id: lib_id,
                                boot_gen,
                                offset: 0,
                                items: page.items,
                                total,
                            })
                            .is_err()
                        {
                            return;
                        }
                        offset += n;
                        if n == 0 || offset >= total {
                            return;
                        }
                        batch_offset = offset as usize;
                        continue;
                    }
                    if batch.is_empty() {
                        batch_offset = offset as usize;
                        let remaining = (total - offset).max(0) as usize;
                        batch.reserve(remaining.min(BG_HYDRATE_BATCH_ITEMS));
                    }
                    batch.extend(page.items);
                    offset += n;
                    let done = n == 0 || offset >= total;
                    if done || batch.len() >= BG_HYDRATE_BATCH_ITEMS {
                        if !batch.is_empty()
                            && (cancelled()
                                || tx
                                    .send(BgHydrateMsg::Page {
                                        library_id: lib_id,
                                        boot_gen,
                                        offset: batch_offset,
                                        items: std::mem::take(&mut batch),
                                        total,
                                    })
                                    .is_err())
                        {
                            return;
                        }
                        if done {
                            return;
                        }
                        batch_offset = offset as usize;
                    }
                }
            });
        if spawned.is_ok() {
            self.bg_hydrate_rx = Some(rx);
            self.bg_hydrate_cancel = Some(cancel);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn drain_bg_services(&mut self) -> bool {
        let Some(rx) = self.bg_services_rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok(ready) => {
                self.bg_services_rx = None;
                self.plugin_host = ready.plugin_host;
                self.services = ready.services;
                if self.services.plugin_mcp_bridge().is_none() {
                    self.services
                        .set_plugin_mcp_bridge(Some(make_plugin_mcp_bridge(Arc::clone(
                            &self.plugin_host,
                        ))));
                }
                self.sync_services_selection();
                self.sync_translator_status_bridge();
                self.sync_watched_folders_service();
                if self.zotero_local.data_dir.is_empty() {
                    self.refresh_zotero_local_dir();
                }
                let _ = self.refresh_service_status();
                self.sync_conflicts = self.services.sync_conflicts();
                self.fulltext_progress = self.services.fulltext_progress();
                self.sync_plugins_ui();
                trace_mark(
                    "bg_services_ready",
                    &format!(
                        "connector={} plugins={}",
                        self.service_status.connector_running,
                        self.plugins.plugins.len()
                    ),
                );
                true
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.bg_services_rx = None;
                false
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn drain_bg_hydration(&mut self) -> bool {
        let mut changed = false;
        let mut groups_changed = false;
        let mut items_changed = false;
        let mut disconnected = false;
        if let Some(rx) = self.bg_hydrate_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(BgHydrateMsg::Collections {
                        library_id,
                        boot_gen,
                        collections,
                    }) => {
                        if library_id == self.library_id && boot_gen == self.boot_generation {
                            self.collections = collections;
                            changed = true;
                        }
                    }
                    Ok(BgHydrateMsg::Groups {
                        library_id,
                        boot_gen,
                        groups,
                    }) => {
                        if library_id == self.library_id && boot_gen == self.boot_generation {
                            self.groups = groups;
                            groups_changed = true;
                            changed = true;
                        }
                    }
                    Ok(BgHydrateMsg::Page {
                        library_id,
                        boot_gen,
                        offset,
                        items,
                        total,
                    }) => {
                        if library_id == self.library_id && boot_gen == self.boot_generation {
                            if offset == 0 {
                                self.items = items;
                            } else if offset == self.items.len() {
                                self.items.extend(items);
                            } else {
                                // Out of step with what is shown; the next view change reloads.
                                continue;
                            }
                            self.total_items = total;
                            self.bg_hydrate_batches += 1;
                            items_changed = true;
                            changed = true;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if changed {
            self.items_revision = self.items_revision.wrapping_add(1);
            if items_changed {
                trace_mark(
                    "bg_items_page",
                    &format!(
                        "loaded={} total={} batches={}",
                        self.items.len(),
                        self.total_items,
                        self.bg_hydrate_batches
                    ),
                );
            } else if groups_changed {
                trace_mark("bg_groups_ready", &format!("groups={}", self.groups.len()));
            }
            // The last page is in: a selected item that the list does not hold is hidden.
            self.reconcile_selection(false);
        }
        if disconnected {
            self.bg_hydrate_rx = None;
        }
        changed
    }

    pub fn refresh_items(&mut self) {
        self.reload_items_sync();
    }

    pub fn reload_items_sync(&mut self) {
        let query = self.items_query();
        let result = filter_query::run_items_query(&*self.db, query);
        self.apply_items_result(result);
        self.bump_items_revision();
    }

    /// Mark the item list's rows as changed (see [`AppState::items_revision`]).
    pub fn bump_items_revision(&mut self) {
        self.items_revision = self.items_revision.wrapping_add(1);
    }

    /// Changes whenever the item list's rows may have changed. Adds the load generation, which
    /// every query result put on screen raises (including background search results), to
    /// [`AppState::items_revision`]; both only grow, so any change to either changes the sum.
    pub fn list_rows_revision(&self) -> u64 {
        self.items_revision.wrapping_add(self.boot_generation)
    }

    fn build_list_options(&self, limit: i64, offset: i64) -> ListOptions {
        self.build_list_options_for(self.library_id, &self.view, limit, offset)
    }

    pub(super) fn build_list_options_for(
        &self,
        library_id: i64,
        view: &LibraryView,
        limit: i64,
        offset: i64,
    ) -> ListOptions {
        let mut opts = ListOptions {
            library: Some(library_id),
            limit: Some(limit),
            offset: Some(offset),
            fields: vec![
                "DOI".into(),
                "url".into(),
                "volume".into(),
                "issue".into(),
                "pages".into(),
                "dateModified".into(),
                "citationKey".into(),
                "language".into(),
                "publisher".into(),
                "abstractNote".into(),
                "extra".into(),
            ],
            include: vec!["creators".into(), "tags".into()],
            ..Default::default()
        };

        match view {
            LibraryView::MyLibrary => {}
            LibraryView::Unfiled => opts.unfiled = true,
            LibraryView::Publications => opts.publications = true,
            LibraryView::Trash => opts.trash = true,
            LibraryView::Duplicates => {}
            LibraryView::Collection(k) => opts.collection = Some(k.clone()),
            // The full compiled search (collections, notes, full text, dates, options) so
            // paging, sorting and totals come from SQL instead of a client-side filter.
            LibraryView::SavedSearch(k) => {
                let def = self.saved_search_defs.iter().find(|s| &s.key == k);
                saved_search_full::apply_view_filter(&*self.db, def, &mut opts);
            }
        }

        if let Some(ref tree) = self.active_advanced_search_tree {
            let saved_opts = self
                .active_advanced_search
                .as_ref()
                .map(|a| a.options)
                .unwrap_or_default();
            saved_search_full::apply_active_advanced_tree_filter(
                &*self.db,
                tree,
                self.active_advanced_search_level,
                saved_opts,
                &mut opts,
            );
        } else if let Some(ref adv) = self.active_advanced_search {
            saved_search_full::apply_active_advanced_filter(&*self.db, adv, &mut opts);
        }

        if !self.tag_filter.is_empty() {
            opts.tags = Some(self.tag_filter.clone());
        }
        if !self.filter_query.trim().is_empty() && self.qmode != QuickSearchMode::Semantic {
            let used_structured = filter_query::apply_structured_quick_query(
                &*self.db,
                &self.filter_query,
                self.qmode,
                &mut opts,
            );
            if !used_structured {
                opts.q = Some(self.filter_query.trim().to_owned());
                opts.qmode = self.qmode.db_qmode().map(str::to_owned);
            }
        }
        if let Some(first) = self.sort_levels.first() {
            opts.sort = Some(first.key.clone());
            opts.dir = Some(first.dir.as_str().to_owned());
        }
        if self.sort_levels.len() > 1 {
            let then = self.sort_levels[1..]
                .iter()
                .map(|l| format!("{}:{}", l.key, l.dir.as_str()))
                .collect::<Vec<_>>()
                .join(",");
            opts.then = Some(then);
        }
        opts
    }

    pub fn load_selected_detail_sync(&mut self) {
        if let Some(ref key) = self.primary_selected {
            self.selected_detail = get_item_detail(&*self.db, key).ok().flatten();
        } else {
            self.selected_detail = None;
        }
    }

    /// Push the active library/view/collection/item selection into `ServicesManager` so
    /// `GET /api/ui/selection` and `/connector/getSelectedCollection` always reflect live UI state.
    pub fn sync_services_selection(&self) {
        let (kind, collection_key, view_key) = match &self.view {
            LibraryView::MyLibrary => ("library", None, None),
            LibraryView::Unfiled => ("unfiled", None, None),
            LibraryView::Publications => ("publications", None, None),
            LibraryView::Trash => ("trash", None, None),
            LibraryView::Duplicates => ("duplicates", None, None),
            LibraryView::Collection(k) => ("collection", Some(k.as_str()), Some(k.as_str())),
            LibraryView::SavedSearch(k) => ("search", None, Some(k.as_str())),
        };
        let key = self.primary_selected.as_deref().or(view_key);
        self.services
            .set_ui_selection(kind, key, collection_key, self.library_id);
    }

    pub fn set_view(&mut self, view: LibraryView, cx: &mut Context<Self>) {
        if let LibraryView::Collection(ref key) = view {
            self.record_recent_collection(key);
        }
        self.selected_views.clear();
        self.view = view;
        self.active_tab = ActiveTab::Library;
        if matches!(self.view, LibraryView::Duplicates) {
            self.ensure_duplicates_loaded_async(cx);
        }
        if self.async_ui_ops_ok() {
            self.items.clear();
            self.groups.clear();
            self.total_items = 0;
            self.fulltext_hits.clear();
            self.fulltext_total = 0;
            self.hybrid_search_hits.clear();
            self.bump_items_revision();
            self.selected_keys.clear();
            self.primary_selected = None;
            self.focus_index = 0;
            self.selected_detail = None;
            self.editing_field = None;
            self.editing_note_key = None;
            self.invalidate_selection_cache();
            self.sync_services_selection();
            self.select_first_after_query = true;
            self.reload_items_async_or_sync(cx);
            cx.notify();
            return;
        }
        self.reload_items_sync();
        if let Some(first) = self.items.first().map(|i| i.key.clone()) {
            self.selected_keys = vec![first.clone()];
            self.primary_selected = Some(first);
            self.focus_index = 0;
        } else {
            self.selected_keys.clear();
            self.primary_selected = None;
        }
        self.invalidate_selection_cache();
        self.load_selected_detail_sync();
        self.sync_services_selection();
        #[cfg(target_arch = "wasm32")]
        self.spawn_wasm_hydration_if_needed(cx);
        cx.notify();
    }

    /// Switch active library and view in one atomic transition, avoiding double reloads when
    /// navigating between My Library and group libraries.
    pub fn switch_library(&mut self, library_id: i64, view: LibraryView, cx: &mut Context<Self>) {
        if self.library_id == library_id {
            self.set_view(view, cx);
            return;
        }
        self.library_id = library_id;
        if let LibraryView::Collection(ref key) = view {
            self.record_recent_collection(key);
        }
        self.selected_views.clear();
        self.view = view;
        self.active_tab = ActiveTab::Library;
        self.tag_filter.clear();
        self.filter_query.clear();
        self.selected_views.clear();
        self.active_advanced_search = None;
        self.active_advanced_search_tree = None;
        self.active_advanced_search_level = zn_search::searches::types::SearchResultLevel::TopLevelItems;
        self.fulltext_hits.clear();
        self.fulltext_total = 0;
        self.hybrid_search_hits.clear();
        self.expanded_items.clear();
        self.item_children.clear();
        self.selected_keys.clear();
        self.primary_selected = None;
        self.focus_index = 0;
        self.selected_detail = None;
        self.editing_field = None;
        self.editing_note_key = None;
        self.invalidate_selection_cache();
        self.duplicates_loaded = false;
        self.duplicates_library_id = None;
        self.duplicates_loading = false;
        self.tags_loaded = false;
        self.tags_loading = false;
        self.tags_library_id = None;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.bg_tags_rx = None;
            self.cancel_background_hydration();
        }
        self.sync_services_selection();
        if self.async_ui_ops_ok() {
            self.items.clear();
            self.groups.clear();
            self.total_items = 0;
            self.collections.clear();
            self.tags.clear();
            self.auto_only_tags.clear();
            self.bump_items_revision();
            self.search_generation = self.search_generation.wrapping_add(1);
            self.search_pending = true;
            self.select_first_after_query = true;
            self.reload_all_async(cx);
            cx.notify();
        } else {
            self.reload_all_sync();
            if let Some(first) = self.items.first().map(|i| i.key.clone()) {
                self.selected_keys = vec![first.clone()];
                self.primary_selected = Some(first);
                self.focus_index = 0;
            }
            self.invalidate_selection_cache();
            self.load_selected_detail_sync();
            self.sync_services_selection();
            #[cfg(target_arch = "wasm32")]
            self.spawn_wasm_hydration_if_needed(cx);
            cx.notify();
        }
    }

    pub fn select_item(
        &mut self,
        key: String,
        index: usize,
        shift: bool,
        ctrl: bool,
        cx: &mut Context<Self>,
    ) {
        if self.set_keys_read(std::slice::from_ref(&key), true) {
            self.save_read_state_now();
        }
        if ctrl {
            if let Some(pos) = self.selected_keys.iter().position(|k| k == &key) {
                self.selected_keys.remove(pos);
            } else {
                self.selected_keys.push(key.clone());
            }
            self.primary_selected = self.selected_keys.last().cloned();
        } else if shift && !self.items.is_empty() {
            let lo = self.focus_index.min(index);
            let hi = self.focus_index.max(index).min(self.items.len() - 1);
            self.selected_keys = self.items[lo..=hi].iter().map(|i| i.key.clone()).collect();
            self.primary_selected = Some(key);
        } else {
            self.selected_keys = vec![key.clone()];
            self.primary_selected = Some(key);
        }
        self.invalidate_selection_cache();
        self.focus_index = index;
        self.editing_field = None;
        self.editing_note_key = None;
        self.load_selected_detail_sync();
        self.sync_services_selection();
        if !self.plugins.sections.is_empty() {
            self.refresh_plugin_sections(cx);
        }
        cx.notify();
    }

    /// Toggle an item's checkbox selection without clearing other selected items.
    /// Holding Shift selects the contiguous range from `focus_index` to `index` and merges it.
    pub fn toggle_select_item(
        &mut self,
        key: String,
        index: usize,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        if shift && !self.items.is_empty() {
            let lo = self.focus_index.min(index);
            let hi = self.focus_index.max(index).min(self.items.len() - 1);
            let mut existing: HashSet<String> = self.selected_keys.iter().cloned().collect();
            for item in &self.items[lo..=hi] {
                if existing.insert(item.key.clone()) {
                    self.selected_keys.push(item.key.clone());
                }
            }
            self.primary_selected = Some(key);
        } else if let Some(pos) = self.selected_keys.iter().position(|k| k == &key) {
            self.selected_keys.remove(pos);
            if self.primary_selected.as_deref() == Some(key.as_str()) {
                self.primary_selected = self.selected_keys.last().cloned();
            }
        } else {
            self.selected_keys.push(key.clone());
            self.primary_selected = Some(key);
        }
        self.invalidate_selection_cache();
        self.focus_index = index;
        self.editing_field = None;
        self.editing_note_key = None;
        self.load_selected_detail_sync();
        self.sync_services_selection();
        if !self.plugins.sections.is_empty() {
            self.refresh_plugin_sections(cx);
        }
        cx.notify();
    }

    /// Select all loaded items in the current list, or clear the selection if all are already selected.
    pub fn toggle_select_all_items(&mut self, cx: &mut Context<Self>) {
        if self.items.is_empty() {
            return;
        }
        if self.all_items_selected() {
            self.selected_keys.clear();
            self.primary_selected = None;
        } else {
            self.selected_keys = self.items.iter().map(|it| it.key.clone()).collect();
            self.primary_selected = self.selected_keys.first().cloned();
        }
        self.invalidate_selection_cache();
        self.editing_field = None;
        self.editing_note_key = None;
        self.load_selected_detail_sync();
        self.sync_services_selection();
        if !self.plugins.sections.is_empty() {
            self.refresh_plugin_sections(cx);
        }
        cx.notify();
    }

    /// Deselect all items in the current list.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selected_keys.is_empty() && self.primary_selected.is_none() {
            return;
        }
        self.selected_keys.clear();
        self.invalidate_selection_cache();
        self.primary_selected = None;
        self.editing_field = None;
        self.editing_note_key = None;
        self.load_selected_detail_sync();
        self.sync_services_selection();
        if !self.plugins.sections.is_empty() {
            self.refresh_plugin_sections(cx);
        }
        cx.notify();
    }

    pub fn save_read_state_now(&self) {
        if self.is_demo {
            return;
        }
        if let Some(ref path) = self.read_state_path {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let snapshot = self.read_state_snapshot();
                if bg_persist::should_persist_sync() {
                    let _ = read_state::save_read_state(path, &snapshot);
                } else {
                    bg_persist::enqueue(path.clone(), read_state::render_read_state(&snapshot));
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = path;
            }
        }
    }

    pub fn mark_read(&mut self, key: &str, read: bool, cx: &mut Context<Self>) {
        if self.set_keys_read(&[key.to_owned()], read) {
            self.save_read_state_now();
            cx.notify();
        }
    }

    /// Space / M and "Mark as Read / Unread": when every item is read they all become unread,
    /// otherwise they all become read. The change is saved at once.
    pub fn toggle_read(&mut self, keys: &[String], cx: &mut Context<Self>) {
        if keys.is_empty() {
            return;
        }
        let all_read = keys.iter().all(|k| !self.is_key_unread_in_list(k));
        if self.set_keys_read(keys, !all_read) {
            self.save_read_state_now();
            cx.notify();
        }
    }

    /// Returns `true` when the active library takes no changes.
    pub fn is_active_library_readonly(&self) -> bool {
        self.is_library_readonly(self.library_id)
    }

    /// Everything is read-only when [`Self::library_read_only`] is set; else a group library that
    /// is not editable or was removed.
    fn is_library_readonly(&self, library_id: i64) -> bool {
        self.library_read_only
            || (library_id != USER_LIBRARY
                && self
                    .libraries
                    .iter()
                    .find(|l| l.id == library_id)
                    .is_some_and(|l| !l.editable || l.removed))
    }

    /// The library the item `key` lives in; the active one when there is no such item.
    fn owning_library(&self, key: &str) -> i64 {
        library_of_item(&*self.db, key)
            .ok()
            .flatten()
            .unwrap_or(self.library_id)
    }

    fn read_only_message(&self) -> String {
        match &self.library_read_only_reason {
            Some(reason) if self.library_read_only => reason.clone(),
            _ if self.library_read_only => "This library is read-only.".to_owned(),
            _ => "This group library is read-only.".to_owned(),
        }
    }

    /// Why an edit that the caller keeps (a note) was not saved.
    fn read_only_save_error(&self) -> String {
        match &self.library_read_only_reason {
            Some(reason) if self.library_read_only => reason.clone(),
            _ => "This library is read-only, so changes can't be saved.".to_owned(),
        }
    }

    fn guard_library_writable(&mut self, library_id: i64, cx: &mut Context<Self>) -> bool {
        if self.is_library_readonly(library_id) {
            let message = self.read_only_message();
            self.toast(message, None, ToastKind::Error, cx);
            false
        } else {
            true
        }
    }

    fn guard_writable(&mut self, cx: &mut Context<Self>) -> bool {
        self.guard_library_writable(self.library_id, cx)
    }

    /// Reveal and select `key` in the Library view, clearing conflicting tag/search filters
    /// or falling back to `MyLibrary` (or `Trash` if trashed) so the item is always found.
    pub fn reveal_item_sync(&mut self, key: &str) -> bool {
        self.active_tab = ActiveTab::Library;

        let mut pos = self.items.iter().position(|i| i.key == key);
        if pos.is_none()
            && (!self.tag_filter.is_empty()
                || !self.filter_query.is_empty()
                || self.active_advanced_search.is_some()
                || self.active_advanced_search_tree.is_some())
        {
            self.tag_filter.clear();
            self.filter_query.clear();
            self.active_advanced_search = None;
            self.active_advanced_search_tree = None;
            self.active_advanced_search_level = zn_search::searches::types::SearchResultLevel::TopLevelItems;
            self.selected_views.clear();
            self.reload_items_sync();
            pos = self.items.iter().position(|i| i.key == key);
        }
        if pos.is_none() && self.view != LibraryView::MyLibrary {
            self.view = LibraryView::MyLibrary;
            self.reload_items_sync();
            pos = self.items.iter().position(|i| i.key == key);
        }
        if pos.is_none() {
            if let Ok(Some(det)) = get_item_detail(&*self.db, key) {
                let deleted = det.data.get("deleted").is_some_and(|v| {
                    v.as_bool() == Some(true) || v.as_i64().is_some_and(|n| n != 0)
                });
                if deleted
                    && self.view != LibraryView::Trash
                {
                    self.view = LibraryView::Trash;
                    self.reload_items_sync();
                    pos = self.items.iter().position(|i| i.key == key);
                }
            }
        }

        let Some(idx) = pos else {
            return false;
        };

        if self.set_keys_read(&[key.to_owned()], true) {
            self.save_read_state_now();
        }
        // A collapsed group would hide the revealed row.
        if !self.collapsed_groups.is_empty() {
            self.collapsed_groups.clear();
            self.bump_items_revision();
        }
        self.selected_keys = vec![key.to_owned()];
        self.invalidate_selection_cache();
        self.primary_selected = Some(key.to_owned());
        self.pending_scroll_to_item = Some(key.to_owned());
        self.focus_index = idx;
        self.editing_field = None;
        self.editing_note_key = None;
        self.load_selected_detail_sync();
        self.sync_services_selection();
        self.plugin_sections_stale = !self.plugins.sections.is_empty();
        true
    }

    pub fn reveal_item(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let found = self.reveal_item_sync(key);
        if self.plugin_sections_stale {
            self.refresh_plugin_sections(cx);
        }
        cx.notify();
        found
    }

    /// Whether the item list is still being loaded in the background (startup hydration).
    fn library_still_loading(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.bg_hydrate_rx.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Reveal `key` and open `open_attachment` (`"primary"` = the best readable attachment).
    /// When the item is not loaded yet (startup hydration, or an empty list waiting for its
    /// database), the reveal is kept and replayed once the list has loaded.
    /// Returns true when the item was revealed now.
    pub fn reveal_item_when_loaded(
        &mut self,
        key: &str,
        open_attachment: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.reveal_item(key, cx) {
            self.pending_reveal_after_load = None;
            if let Some(att) = open_attachment.as_deref() {
                self.open_revealed_attachment(key, att, cx);
            }
            return true;
        }
        if self.library_still_loading() || self.items.is_empty() {
            self.queue_reveal_when_loaded(key.to_owned(), open_attachment);
        }
        false
    }

    /// Keep a reveal of `key` until the next load of the list (see `replay_pending_reveal`).
    /// A newer reveal replaces an older one.
    pub fn queue_reveal_when_loaded(&mut self, key: String, open_attachment: Option<String>) {
        self.pending_reveal_after_load = Some((key, open_attachment));
    }

    pub fn has_pending_reveal_after_load(&self) -> bool {
        self.pending_reveal_after_load.is_some()
    }

    /// Retry a queued reveal. Returns the revealed key and the attachment to open.
    /// While the list is still loading without the item, the reveal stays queued. A finished
    /// load that is not empty and lacks the item drops it, so it never fires later by surprise.
    pub fn replay_pending_reveal_sync(&mut self) -> Option<(String, Option<String>)> {
        let (key, open_attachment) = self.pending_reveal_after_load.take()?;
        let loaded = !self.library_still_loading() || self.items.iter().any(|i| i.key == key);
        if loaded && self.reveal_item_sync(&key) {
            return Some((key, open_attachment));
        }
        if !loaded || self.items.is_empty() {
            self.pending_reveal_after_load = Some((key, open_attachment));
        }
        None
    }

    /// [`Self::replay_pending_reveal_sync`], then open the requested attachment.
    /// Returns true when the queued item was revealed.
    pub fn replay_pending_reveal(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((key, open_attachment)) = self.replay_pending_reveal_sync() else {
            return false;
        };
        if let Some(att) = open_attachment.as_deref() {
            self.open_revealed_attachment(&key, att, cx);
        }
        cx.notify();
        true
    }

    /// Open the attachment a reveal asked for: a named attachment key, or for `"primary"` (or an
    /// empty name) the item's primary attachment, else its best readable child (PDF, EPUB, page).
    fn open_revealed_attachment(&mut self, item_key: &str, open_att: &str, cx: &mut Context<Self>) {
        let item = self.items.iter().find(|i| i.key == item_key);
        let item_title = item.map(|i| i.title.clone()).unwrap_or_default();
        let detail = self
            .selected_detail
            .as_ref()
            .filter(|_| self.primary_selected.as_deref() == Some(item_key));
        let wanted = open_att.trim();
        let target: Option<(String, String)> = if !wanted.is_empty() && wanted != "primary" {
            let att_title = detail
                .and_then(|d| d.children.iter().find(|c| c.key == wanted))
                .map(|c| c.title.clone())
                .unwrap_or_default();
            Some((wanted.to_owned(), att_title))
        } else if let Some(pa) = item.and_then(|i| i.primary_attachment.as_ref()) {
            Some((pa.key.clone(), String::new()))
        } else if let Some(c) = detail.and_then(|d| readable_child_attachment(&d.children)) {
            Some((c.key.clone(), c.title.clone()))
        } else {
            get_item_detail(&*self.db, item_key)
                .ok()
                .flatten()
                .and_then(|d| {
                    readable_child_attachment(&d.children).map(|c| (c.key.clone(), c.title.clone()))
                })
        };
        let Some((att_key, att_title)) = target else {
            return;
        };
        // Reader tabs carry the parent item's title, like opening the item from the list.
        let title = [item_title, att_title]
            .into_iter()
            .find(|t| !t.trim().is_empty())
            .unwrap_or_else(|| "(untitled)".to_owned());
        self.open_attachment_tab(&att_key, &title, item_key, cx);
    }

    /// Consume the item the list should scroll to and focus after a reveal.
    pub fn take_pending_scroll_to_item(&mut self) -> Option<String> {
        self.pending_scroll_to_item.take()
    }

    pub fn has_pending_scroll_to_item(&self) -> bool {
        self.pending_scroll_to_item.is_some()
    }

    /// The item the list should scroll to after a reveal, without consuming it.
    pub fn pending_scroll_to_item(&self) -> Option<&str> {
        self.pending_scroll_to_item.as_deref()
    }

    /// Consume the request to bring the main library window to the front after a reveal.
    pub fn take_pending_reveal_activate(&mut self) -> bool {
        std::mem::take(&mut self.pending_reveal_activate)
    }

    fn invalidate_selection_cache(&self) {
        self.selection_set_cache.borrow_mut().invalidate();
    }

    /// O(1) membership check against [`Self::selected_keys`].
    pub fn is_selected(&self, key: &str) -> bool {
        let len = self.selected_keys.len();
        if len == 0 {
            return false;
        }
        if len == 1 {
            return self.selected_keys[0] == key;
        }
        if len <= 16 {
            return self.selected_keys.iter().any(|k| k == key);
        }
        let mut cache = self.selection_set_cache.borrow_mut();
        if !cache.matches(&self.selected_keys) {
            cache.rebuild(&self.selected_keys);
        }
        cache.keys.contains(key)
    }

    /// Returns `true` when [`Self::items`] is non-empty and every loaded item is selected.
    /// O(1) whenever fewer than all items are selected, and O(N) via a `HashSet` otherwise.
    pub fn all_items_selected(&self) -> bool {
        if self.items.is_empty() || self.selected_keys.len() < self.items.len() {
            return false;
        }
        if self.selected_keys.len() <= 16 {
            let selected: HashSet<&str> = self.selected_keys.iter().map(String::as_str).collect();
            return self.items.iter().all(|it| selected.contains(it.key.as_str()));
        }
        let mut cache = self.selection_set_cache.borrow_mut();
        if !cache.matches(&self.selected_keys) {
            cache.rebuild(&self.selected_keys);
        }
        self.items.iter().all(|it| cache.keys.contains(it.key.as_str()))
    }

    pub fn is_unread(&self, item: &ItemSummary) -> bool {
        self.show_unread_dots && self.key_is_unread(&item.key, &item.date_added)
    }

    pub fn toggle_item_children(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.expanded_items.contains(key) {
            self.expanded_items.remove(key);
        } else {
            self.expanded_items.insert(key.to_owned());
            if !self.item_children.contains_key(key) {
                if let Ok(Some(det)) = get_item_detail(&*self.db, key) {
                    self.item_children.insert(key.to_owned(), det.children);
                }
            }
        }
        self.bump_items_revision();
        cx.notify();
    }

    pub fn set_filter_query(&mut self, q: String, cx: &mut Context<Self>) {
        self.filter_query = q;
        if self.qmode == QuickSearchMode::Semantic {
            let text = self.filter_query.clone();
            if text.trim().is_empty() {
                self.hybrid_search_hits.clear();
                self.search_pending = false;
                self.reload_items_async_or_sync(cx);
            } else {
                self.run_hybrid_semantic_search(&text, cx);
            }
        } else {
            self.reload_items_async_or_sync(cx);
        }
        cx.notify();
    }

    pub fn set_qmode(&mut self, m: QuickSearchMode, cx: &mut Context<Self>) {
        self.qmode = m;
        if m == QuickSearchMode::Semantic {
            let text = self.filter_query.clone();
            if text.trim().is_empty() {
                self.hybrid_search_hits.clear();
                self.reload_items_async_or_sync(cx);
            } else {
                self.run_hybrid_semantic_search(&text, cx);
            }
        } else {
            self.hybrid_search_hits.clear();
            self.reload_items_async_or_sync(cx);
        }
        self.save_prefs_now();
        cx.notify();
    }

    pub fn set_view_mode(&mut self, m: ViewMode, cx: &mut Context<Self>) {
        self.view_mode = m;
        self.save_prefs_now();
        cx.notify();
    }

    pub fn set_group_by(&mut self, g: GroupBy, cx: &mut Context<Self>) {
        self.group_by = g;
        self.bump_items_revision();
        if let Some(key) = g.api_key() {
            let dir = g.default_dir();
            self.sort_levels.retain(|l| l.key != key);
            self.sort_levels.insert(
                0,
                SortLevel {
                    key: key.to_owned(),
                    dir,
                },
            );
            self.sort_levels.truncate(4);
        }
        self.reload_items_async_or_sync(cx);
        self.save_prefs_now();
        cx.notify();
    }

    pub fn set_sort_levels(&mut self, levels: Vec<SortLevel>, cx: &mut Context<Self>) {
        self.sort_levels = levels;
        self.reload_items_async_or_sync(cx);
        self.save_prefs_now();
        cx.notify();
    }

    pub fn toggle_tag_filter(&mut self, tag: &str, cx: &mut Context<Self>) {
        if let Some(pos) = self.tag_filter.iter().position(|t| t == tag) {
            self.tag_filter.remove(pos);
        } else {
            self.tag_filter.push(tag.to_owned());
        }
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    pub fn remove_tag_filter(&mut self, tag: &str, cx: &mut Context<Self>) {
        let before = self.tag_filter.len();
        self.tag_filter.retain(|t| t != tag);
        if self.tag_filter.len() != before {
            self.reload_items_async_or_sync(cx);
            cx.notify();
        }
    }

    pub fn clear_tag_filter(&mut self, cx: &mut Context<Self>) {
        if !self.tag_filter.is_empty() {
            self.tag_filter.clear();
            self.reload_items_async_or_sync(cx);
            cx.notify();
        }
    }

    pub fn rename_tag(&mut self, old: &str, new: &str, cx: &mut Context<Self>) {
        trash_files::rename_tag_in_app(self, old, new, cx);
    }

    pub fn merge_tag(&mut self, source: &str, target: &str, cx: &mut Context<Self>) {
        trash_files::merge_tag_in_app(self, source, target, cx);
    }

    pub fn delete_tag(&mut self, tag: &str, cx: &mut Context<Self>) {
        trash_files::delete_tag_in_app(self, tag, cx);
    }

    pub fn assign_color_tag_by_slot(
        &mut self,
        slot_1_to_9: usize,
        item_keys: &[String],
        cx: &mut Context<Self>,
    ) {
        if !(1..=9).contains(&slot_1_to_9) || item_keys.is_empty() || !self.guard_writable(cx) {
            return;
        }
        let pos = slot_1_to_9 - 1;
        let Some(tag_name) = self
            .tag_colors
            .values()
            .find(|c| c.position == pos)
            .map(|c| c.name.clone())
        else {
            self.toast(
                format!("No coloured tag in slot {slot_1_to_9}"),
                Some("Right-click a tag and choose Assign Colour to map slots 1–9.".into()),
                ToastKind::Info,
                cx,
            );
            return;
        };
        let all_have = item_keys.iter().all(|k| {
            get_item_detail(&*self.db, k)
                .ok()
                .flatten()
                .is_some_and(|d| d.tags.iter().any(|t| t.tag == tag_name))
        });
        for k in item_keys {
            if all_have {
                let _ = remove_tags(&*self.db, k, &[tag_name.clone()]);
            } else {
                let _ = add_tags(&*self.db, k, &[tag_name.clone()]);
            }
        }
        self.reindex_items(item_keys);
        self.services.acknowledge_db_self_write();
        self.reload_after_write(cx);
        self.toast(
            if all_have {
                format!("Removed #{tag_name}")
            } else {
                format!("Tagged with #{tag_name}")
            },
            Some(format!("Slot {slot_1_to_9} · {} item(s)", item_keys.len())),
            ToastKind::Success,
            cx,
        );
    }

    pub fn toggle_star(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let is_starred = self
            .items
            .iter()
            .find(|i| i.key == key)
            .and_then(|i| i.tags.as_ref())
            .map(|ts| ts.iter().any(|t| t.tag == "Starred"))
            .unwrap_or(false);
        let res = if is_starred {
            remove_tags(&*self.db, key, &["Starred".into()])
        } else {
            add_tags(&*self.db, key, &["Starred".into()])
        };
        match res {
            Ok(_) => {
                self.reindex_item(key);
                self.services.acknowledge_db_self_write();
                self.reload_after_write(cx);
            }
            Err(e) => self.toast(
                "Could not change the star",
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }

    /// Patch a single top-level item row in `self.items` from a freshly written `ItemDetail`
    /// without re-querying 500 rows, `COUNT(*)`, or group buckets.
    fn update_item_summary_in_place(&mut self, key: &str, detail: &ItemDetail) -> bool {
        let Some(item) = self.items.iter_mut().find(|it| it.key == key) else {
            return false;
        };
        let cols = zn_db::db::keys::derive_columns(&detail.data);
        item.item_type = detail
            .data
            .get("itemType")
            .and_then(Value::as_str)
            .unwrap_or(&item.item_type)
            .to_owned();
        item.title = cols.title;
        item.creators_summary = cols.creators_summary;
        item.year = cols.year;
        item.publication = cols.publication;
        item.tags = Some(detail.tags.clone());
        if let Some(arr) = detail.data.get("creators").and_then(Value::as_array) {
            let creators = arr
                .iter()
                .map(|v| {
                    zn_db::db::items::format_creator_initials(
                        v.get("firstName").and_then(Value::as_str),
                        v.get("lastName").and_then(Value::as_str),
                        v.get("name").and_then(Value::as_str),
                    )
                })
                .filter(|s| !s.is_empty())
                .collect();
            item.creators = Some(creators);
        } else if detail.data.contains_key("creators") {
            item.creators = Some(Vec::new());
        }
        if let Some(fields) = item.fields.as_mut() {
            for (field_name, slot) in fields.iter_mut() {
                if field_name == "citationKey" {
                    if let Some(ck) = detail
                        .data
                        .get("citationKey")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        *slot = Value::String(ck.to_owned());
                    }
                    continue;
                }
                *slot = match detail.data.get(field_name) {
                    None | Some(Value::Null) => Value::Null,
                    Some(Value::String(s)) if s.is_empty() => Value::Null,
                    Some(Value::String(s)) => Value::String(s.clone()),
                    Some(Value::Number(n)) => Value::String(n.to_string()),
                    Some(other) => other.clone(),
                };
            }
        }
        self.bump_items_revision();
        true
    }

    fn field_affects_sort_or_group(&self, field: &str) -> bool {
        let field_matches_sort = |sort_key: &str| -> bool {
            match field {
                "title" | "note" => sort_key == "title",
                "date" => sort_key == "year",
                "creators" => matches!(sort_key, "creator" | "firstAuthor"),
                "publicationTitle" | "bookTitle" | "proceedingsTitle" | "websiteTitle"
                | "blogTitle" | "forumTitle" | "dictionaryTitle" | "encyclopediaTitle"
                | "university" | "institution" | "publisher" => {
                    matches!(sort_key, "publication" | "publisher") || sort_key == field
                }
                "itemType" => sort_key == "itemType",
                _ => sort_key == field,
            }
        };
        let affects_sort = self
            .sort_levels
            .iter()
            .any(|l| l.key == "dateModified" || field_matches_sort(&l.key));
        let affects_group = match self.group_by {
            GroupBy::None => false,
            GroupBy::Year => field == "date",
            GroupBy::ItemType => field == "itemType",
            GroupBy::Publication => matches!(
                field,
                "publicationTitle"
                    | "bookTitle"
                    | "proceedingsTitle"
                    | "websiteTitle"
                    | "blogTitle"
                    | "forumTitle"
                    | "dictionaryTitle"
                    | "encyclopediaTitle"
                    | "university"
                    | "institution"
                    | "publisher"
            ),
            GroupBy::FirstAuthor => field == "creators",
            GroupBy::DateAdded => false,
            GroupBy::DateModified => true,
            GroupBy::HasPdf => false,
            GroupBy::Language => field == "language",
            GroupBy::Publisher => field == "publisher",
        };
        affects_sort || affects_group
    }

    /// Apply a freshly patched `ItemDetail` in place to `self.items`, `self.item_children`,
    /// and `self.selected_detail`. Returns `true` only when the list order, grouping, or filter
    /// membership may have changed and a list refresh is still needed.
    fn apply_patched_item_in_place(&mut self, key: &str, field: &str, detail: ItemDetail) -> bool {
        let parent_key = detail
            .data
            .get("parentItem")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(parent_key) = parent_key {
            // Child item (e.g. child note): not a top-level row in `self.items`.
            let parent_selected = self.primary_selected.as_deref() == Some(parent_key.as_str());
            let parent_cached = self.item_children.contains_key(&parent_key);
            if parent_selected || parent_cached {
                if let Ok(Some(parent_detail)) = get_item_detail(&*self.db, &parent_key) {
                    if parent_cached {
                        self.item_children
                            .insert(parent_key.clone(), parent_detail.children.clone());
                        self.bump_items_revision();
                    }
                    if parent_selected {
                        self.selected_detail = Some(parent_detail);
                    }
                }
            }
            if self.primary_selected.as_deref() == Some(key) {
                self.selected_detail = Some(detail);
            }
            return false;
        }

        self.update_item_summary_in_place(key, &detail);
        if self.primary_selected.as_deref() == Some(key) {
            self.selected_detail = Some(detail);
        }
        let affects_membership = matches!(field, "deleted" | "collections" | "inPublications" | "tags")
            || matches!(self.view, LibraryView::SavedSearch(_))
            || !self.filter_query.trim().is_empty();
        affects_membership || self.field_affects_sort_or_group(field)
    }

    pub fn patch_item_field(
        &mut self,
        key: &str,
        field: &str,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        // The item's own library decides: the item pane saves a pending edit after the user has
        // already switched to another library.
        if !self.guard_library_writable(self.owning_library(key), cx) {
            return;
        }
        let before = get_item_detail(&*self.db, key)
            .ok()
            .flatten()
            .and_then(|d| d.data.get(field).cloned());
        let after = value.clone();
        let mut patch = Map::new();
        patch.insert(field.to_owned(), value);
        match patch_item(&*self.db, key, &patch) {
            Ok(detail) => {
                if before.as_ref() != Some(&after) {
                    let label = bulk_edit::bulk_field_label(field);
                    self.undo_stack.push(
                        format!("Edit {label}"),
                        crate::undo::UndoAction::ItemFieldEdits {
                            changes: vec![crate::undo::ItemFieldSnapshot {
                                item_key: key.to_owned(),
                                field: field.to_owned(),
                                before,
                                after: Some(after),
                            }],
                        },
                    );
                }
                self.reindex_item(key);
                self.services.acknowledge_db_self_write();
                #[cfg(not(target_arch = "wasm32"))]
                self.live_bib.mark_dirty();
                if self.apply_patched_item_in_place(key, field, detail) {
                    self.reload_items_async_or_sync(cx);
                }
                cx.notify();
            }
            Err(e) => {
                self.toast(
                    "Could not save field",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    /// Store a note's HTML and report whether it was written. Unlike [`Self::patch_item_field`] this shows no message
    /// of its own: the caller keeps the unsaved text and tells the user, with the returned reason, what happened.
    pub fn save_note_html(
        &mut self,
        note_key: &str,
        html: String,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.is_library_readonly(self.owning_library(note_key)) {
            return Err(self.read_only_save_error());
        }
        let mut patch = Map::new();
        patch.insert("note".to_owned(), Value::String(html));
        let detail = patch_item(&*self.db, note_key, &patch).map_err(|e| e.to_string())?;
        self.reindex_item(note_key);
        self.services.acknowledge_db_self_write();
        if self.apply_patched_item_in_place(note_key, "note", detail)
            && !self.filter_query.trim().is_empty()
        {
            self.reload_items_async_or_sync(cx);
        }
        cx.notify();
        Ok(())
    }

    /// Save `html` as a new note next to `original_key` (same parent item, same collections), so an edit that would
    /// overwrite a note changed elsewhere is kept as well. Returns the new note's key.
    pub fn save_note_copy(
        &mut self,
        original_key: &str,
        html: String,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let library_id = self.owning_library(original_key);
        if self.is_library_readonly(library_id) {
            return Err(self.read_only_save_error());
        }
        let original = get_item_detail(&*self.db, original_key)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "The note no longer exists.".to_owned())?;
        let mut map = Map::new();
        map.insert("itemType".into(), json!("note"));
        map.insert("note".into(), Value::String(html));
        if let Some(parent) = original
            .data
            .get("parentItem")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        {
            map.insert("parentItem".into(), json!(parent));
        } else if !original.collections.is_empty() {
            map.insert("collections".into(), json!(original.collections));
        }
        let det = create_item(
            &*self.db,
            &map,
            Some(library_id),
            CreateItemOptions::default(),
        )
        .map_err(|e| e.to_string())?;
        if let Some(key) = det.data.get("key").and_then(Value::as_str) {
            self.reindex_item(key);
        }
        self.services.acknowledge_db_self_write();
        self.reload_items_sync();
        self.load_selected_detail_sync();
        cx.notify();
        Ok(det
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    pub fn add_tag_to_item(&mut self, key: &str, tag: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let clean = tag.trim();
        if clean.is_empty() {
            return;
        }
        let already_had = get_item_detail(&*self.db, key)
            .ok()
            .flatten()
            .is_some_and(|d| d.tags.iter().any(|t| t.tag == clean));
        if add_tags(&*self.db, key, &[clean.to_owned()]).is_ok() {
            if !already_had {
                self.undo_stack.push(
                    format!("Add tag \"{clean}\""),
                    crate::undo::UndoAction::TagMembership {
                        tag: clean.to_owned(),
                        item_keys: vec![key.to_owned()],
                        added: true,
                    },
                );
            }
            self.reindex_item(key);
            self.services.acknowledge_db_self_write();
            self.reload_after_write(cx);
        }
    }

    pub fn remove_tag_from_item(&mut self, key: &str, tag: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let had_tag = get_item_detail(&*self.db, key)
            .ok()
            .flatten()
            .is_some_and(|d| d.tags.iter().any(|t| t.tag == tag));
        if remove_tags(&*self.db, key, &[tag.to_owned()]).is_ok() {
            if had_tag {
                self.undo_stack.push(
                    format!("Remove tag \"{tag}\""),
                    crate::undo::UndoAction::TagMembership {
                        tag: tag.to_owned(),
                        item_keys: vec![key.to_owned()],
                        added: false,
                    },
                );
            }
            self.reindex_item(key);
            self.services.acknowledge_db_self_write();
            self.reload_after_write(cx);
        }
    }

    pub fn create_new_collection(
        &mut self,
        name: &str,
        parent_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        match create_collection(
            &*self.db,
            name,
            parent_key,
            Some(self.library_id),
            CreateCollectionOptions::default(),
        ) {
            Ok(col) => {
                self.services.acknowledge_db_self_write();
                if let Some(pk) = parent_key {
                    self.expanded_collections.insert(pk.to_owned());
                }
                self.reload_after_write(cx);
                self.toast(
                    format!("Created collection \"{}\"", col.name),
                    None,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(e) => {
                self.toast(
                    "Could not create collection",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    pub fn rename_collection(&mut self, key: &str, name: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let patch = UpdateCollectionPatch {
            name: Some(name.to_owned()),
            parent_key: None,
        };
        match update_collection(&*self.db, key, patch) {
            Ok(_) => {
                self.services.acknowledge_db_self_write();
                self.reload_after_write(cx);
            }
            Err(e) => self.toast(
                "Could not rename collection",
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            ),
        }
    }

    pub fn delete_collection(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        if let Err(e) = delete_collection(&*self.db, key) {
            self.toast(
                "Could not delete collection",
                Some(e.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        self.services.acknowledge_db_self_write();
        self.collection_styles.forget(key);
        let _ = self.collection_styles.save_atomic();
        if self.view == LibraryView::Collection(key.to_owned()) {
            self.view = LibraryView::MyLibrary;
        }
        self.reload_after_write(cx);
        self.sync_services_selection();
        self.toast("Deleted collection", None, ToastKind::Success, cx);
    }

    pub fn delete_collection_and_items(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        // Collect this collection and all its descendants
        let mut target_cols = HashSet::new();
        target_cols.insert(key.to_owned());
        let mut changed = true;
        while changed {
            changed = false;
            for c in &self.collections {
                if let Some(ref pk) = c.parent_key {
                    if target_cols.contains(pk) && target_cols.insert(c.key.clone()) {
                        changed = true;
                    }
                }
            }
        }

        let mut item_keys = HashSet::new();
        for ck in &target_cols {
            let mut opts = ListOptions {
                library: Some(self.library_id),
                collection: Some(ck.clone()),
                ..Default::default()
            };
            let Some(keys) = list_every_key(&*self.db, &mut opts) else {
                self.toast(
                    "Could not delete collection",
                    Some("Its items could not be read, so nothing was changed.".to_owned()),
                    ToastKind::Error,
                    cx,
                );
                return;
            };
            item_keys.extend(keys);
        }

        let item_keys: Vec<String> = item_keys.into_iter().collect();
        let changes = match self.write_items_deleted(&item_keys, true) {
            Ok(changes) => changes,
            Err(e) => {
                self.toast(
                    "Could not delete collection",
                    Some(format!("Its items could not be moved to Trash: {e}")),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        };
        self.apply_deleted_changes_in_memory(&changes, true);

        if let Err(e) = delete_collection(&*self.db, key) {
            self.reload_after_write(cx);
            self.toast(
                "Could not delete collection",
                Some(format!("Its items are in Trash. {e}")),
                ToastKind::Error,
                cx,
            );
            return;
        }
        self.services.acknowledge_db_self_write();
        for ck in &target_cols {
            self.collection_styles.forget(ck);
        }
        let _ = self.collection_styles.save_atomic();
        if let LibraryView::Collection(cur) = &self.view {
            if target_cols.contains(cur) {
                self.view = LibraryView::MyLibrary;
            }
        }
        self.reload_after_write(cx);
        self.sync_services_selection();
        self.toast(
            "Deleted collection and items",
            Some(format!("Moved {} item(s) to Trash", changes.len())),
            ToastKind::Success,
            cx,
        );
    }

    pub fn reparent_collection(
        &mut self,
        key: &str,
        new_parent_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        let Some(col) = self.collections.iter().find(|c| c.key == key).cloned() else {
            return;
        };
        if col.parent_key.as_deref() == new_parent_key {
            return;
        }
        // Guard against self-parenting or cycles
        if let Some(target_parent) = new_parent_key {
            if target_parent == key || self.is_descendant_collection(key, target_parent) {
                self.toast(
                    "Cannot move collection into itself",
                    None,
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        }
        let patch = UpdateCollectionPatch {
            name: None,
            parent_key: Some(new_parent_key.map(str::to_owned)),
        };
        match update_collection(&*self.db, key, patch) {
            Ok(_) => {
                self.services.acknowledge_db_self_write();
                if let Some(pk) = new_parent_key {
                    self.expanded_collections.insert(pk.to_owned());
                }
                let target_label = new_parent_key.and_then(|pk| {
                    self.collections
                        .iter()
                        .find(|c| c.key == pk)
                        .map(|c| c.name.clone())
                });
                self.reload_after_write(cx);
                let msg = match target_label {
                    Some(pname) => format!("Moved \"{}\" into \"{pname}\"", col.name),
                    None => format!("Moved \"{}\" to top level", col.name),
                };
                self.toast(msg, None, ToastKind::Success, cx);
            }
            Err(e) => {
                self.toast(
                    "Could not move collection",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    fn is_descendant_collection(&self, ancestor_key: &str, candidate_key: &str) -> bool {
        let mut cur = Some(candidate_key);
        for _ in 0..64 {
            let Some(k) = cur else { return false };
            if k == ancestor_key {
                return true;
            }
            cur = self
                .collections
                .iter()
                .find(|c| c.key == k)
                .and_then(|c| c.parent_key.as_deref());
        }
        false
    }

    pub fn toggle_pin_collection(&mut self, key: &str, cx: &mut Context<Self>) {
        let pinned = self.collection_styles.toggle_pin(key);
        let _ = self.collection_styles.save_atomic();
        let name = self
            .collections
            .iter()
            .find(|c| c.key == key)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Collection".into());
        self.toast(
            if pinned {
                format!("Pinned \"{name}\"")
            } else {
                format!("Unpinned \"{name}\"")
            },
            None,
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_color(&mut self, key: &str, color: Option<&str>, cx: &mut Context<Self>) {
        self.collection_styles.set_color(key, color);
        let _ = self.collection_styles.save_atomic();
        let label = color.and_then(palette_name).unwrap_or("Default");
        self.toast(
            format!("Collection colour: {label}"),
            None,
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_icon(&mut self, key: &str, icon: Option<&str>, cx: &mut Context<Self>) {
        self.collection_styles.set_icon(key, icon);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn set_collection_section(
        &mut self,
        key: &str,
        section: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.collection_styles.set_section(key, section);
        let _ = self.collection_styles.save_atomic();
        if let Some(sec) = section {
            if self.collection_styles.group != CollectionGroupKey::Section {
                self.toast(
                    format!("Moved to section \"{sec}\""),
                    Some("Group collections \"By section\" to see it.".into()),
                    ToastKind::Info,
                    cx,
                );
                return;
            }
        }
        cx.notify();
    }

    pub fn create_collection_section(
        &mut self,
        name: &str,
        assign_collection_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let clean = name.trim();
        if clean.is_empty() {
            return;
        }
        self.collection_styles.add_section(clean);
        if let Some(k) = assign_collection_key {
            self.collection_styles.set_section(k, Some(clean));
        }
        self.collection_styles
            .set_group(CollectionGroupKey::Section);
        let _ = self.collection_styles.save_atomic();
        self.toast(
            format!("Created section \"{clean}\""),
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn rename_collection_section(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let clean = to.trim();
        if clean.is_empty() || clean == from {
            return;
        }
        if self.collection_styles.rename_section(from, clean) {
            let _ = self.collection_styles.save_atomic();
            self.toast(
                format!("Renamed section to \"{clean}\""),
                None,
                ToastKind::Success,
                cx,
            );
        } else {
            self.toast(
                format!("A section named \"{clean}\" already exists"),
                None,
                ToastKind::Error,
                cx,
            );
        }
    }

    pub fn delete_collection_section(&mut self, name: &str, cx: &mut Context<Self>) {
        self.collection_styles.delete_section(name);
        let _ = self.collection_styles.save_atomic();
        self.toast(
            format!("Deleted section \"{name}\""),
            Some("Collections moved back to the default group.".into()),
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_sort(&mut self, sort: CollectionSortKey, cx: &mut Context<Self>) {
        self.collection_styles.set_sort(sort);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn set_collection_group(&mut self, group: CollectionGroupKey, cx: &mut Context<Self>) {
        self.collection_styles.set_group(group);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn toggle_collection_group_collapsed(&mut self, id: &str, cx: &mut Context<Self>) {
        self.collection_styles.toggle_collapsed(id);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    // ---- Saved Search CRUD & live preview ----

    pub fn saved_search_def(&self, key: &str) -> Option<&SavedSearchDef> {
        self.saved_search_defs.iter().find(|s| s.key == key)
    }

    pub fn preview_saved_search_count(
        &self,
        match_all: bool,
        conditions: &[SavedSearchCondition],
    ) -> usize {
        self.preview_saved_search_count_full(match_all, conditions)
    }

    pub fn save_saved_search(
        &mut self,
        edit_key: Option<&str>,
        name: &str,
        match_all: bool,
        conditions: Vec<SavedSearchCondition>,
        cx: &mut Context<Self>,
    ) {
        let clean_name = name.trim();
        let final_name = if clean_name.is_empty() {
            "Untitled Saved Search"
        } else {
            clean_name
        };
        let active: Vec<SavedSearchCondition> = conditions
            .into_iter()
            .filter(|c| !c.value.trim().is_empty())
            .map(|mut c| {
                c.value = c.value.trim().to_owned();
                c
            })
            .collect();
        if active.is_empty() {
            self.toast(
                "Add at least one search condition",
                None,
                ToastKind::Error,
                cx,
            );
            return;
        }
        if !self.guard_library_writable(USER_LIBRARY, cx) {
            return;
        }

        let db_conds: Vec<Value> = active
            .iter()
            .map(|c| {
                json!({
                    "field": c.field,
                    "operator": to_db_search_operator(&c.field, &c.operator),
                    "value": c.value,
                })
            })
            .collect();
        let db_opts = json!({ "match": if match_all { "all" } else { "any" } });
        let clock = SystemClock;

        let saved_key = if let Some(ek) = edit_key {
            if !ek.starts_with("MEM") {
                match update_saved_search(
                    &*self.db,
                    ek,
                    &json!({
                        "name": final_name,
                        "conditions": db_conds,
                        "options": db_opts,
                    }),
                    &clock,
                ) {
                    Ok(s) => s.key,
                    Err(_) => {
                        if let Some(d) = self.saved_search_defs.iter_mut().find(|s| s.key == ek) {
                            d.name = final_name.to_owned();
                            d.match_all = match_all;
                            d.conditions = active.clone();
                        }
                        ek.to_owned()
                    }
                }
            } else {
                if let Some(d) = self.saved_search_defs.iter_mut().find(|s| s.key == ek) {
                    d.name = final_name.to_owned();
                    d.match_all = match_all;
                    d.conditions = active.clone();
                }
                ek.to_owned()
            }
        } else {
            match create_saved_search(
                &*self.db,
                &json!({
                    "name": final_name,
                    "conditions": db_conds,
                    "options": db_opts,
                }),
                &clock,
            ) {
                Ok(s) => s.key,
                Err(_) => {
                    let key = format!("MEM{:05}", self.saved_search_defs.len() + 1);
                    self.saved_search_defs.push(SavedSearchDef {
                        key: key.clone(),
                        name: final_name.to_owned(),
                        match_all,
                        options: SavedSearchOptions::default(),
                        conditions: active.clone(),
                    });
                    key
                }
            }
        };

        self.services.acknowledge_db_self_write();
        self.apply_saved_search_update_sync(&saved_key, final_name, match_all, active);
        self.set_view(LibraryView::SavedSearch(saved_key), cx);
        self.toast(
            if edit_key.is_some() {
                format!("Updated saved search \"{final_name}\"")
            } else {
                format!("Created saved search \"{final_name}\"")
            },
            None,
            ToastKind::Success,
            cx,
        );
    }

    /// Reconciles an edited/created saved search in memory and immediately refreshes
    /// `self.items` if that saved search is currently active.
    pub fn apply_saved_search_update_sync(
        &mut self,
        saved_key: &str,
        final_name: &str,
        match_all: bool,
        active: Vec<SavedSearchCondition>,
    ) {
        self.reload_all_sync();
        // Ensure exact UI operator names remain intact in memory.
        if let Some(d) = self
            .saved_search_defs
            .iter_mut()
            .find(|s| s.key == saved_key)
        {
            d.conditions = active;
            d.match_all = match_all;
            d.name = final_name.to_owned();
        } else {
            self.saved_search_defs.push(SavedSearchDef {
                key: saved_key.to_owned(),
                name: final_name.to_owned(),
                match_all,
                options: SavedSearchOptions::default(),
                conditions: active,
            });
        }
        if let Some(info) = self.saved_searches.iter_mut().find(|s| s.key == saved_key) {
            info.name = final_name.to_owned();
        } else {
            self.saved_searches.push(SavedSearchInfo {
                key: saved_key.to_owned(),
                name: final_name.to_owned(),
            });
        }
        if self.view == LibraryView::SavedSearch(saved_key.to_owned()) {
            self.reload_items_sync();
            self.load_selected_detail_sync();
        }
    }

    pub fn duplicate_saved_search(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(src) = self.saved_search_def(key).cloned() else {
            return;
        };
        let copy_name = format!("{} (Copy)", src.name);
        self.save_saved_search_with_options(
            None,
            &copy_name,
            src.match_all,
            src.conditions,
            src.options,
            cx,
        );
    }

    pub fn rename_saved_search(&mut self, key: &str, new_name: &str, cx: &mut Context<Self>) {
        let clean = new_name.trim();
        if clean.is_empty() || !self.guard_library_writable(USER_LIBRARY, cx) {
            return;
        }
        if !key.starts_with("MEM") {
            if let Err(e) =
                update_saved_search(&*self.db, key, &json!({ "name": clean }), &SystemClock)
            {
                self.toast(
                    "Could not rename saved search",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
            self.services.acknowledge_db_self_write();
        }
        if let Some(d) = self.saved_search_defs.iter_mut().find(|s| s.key == key) {
            d.name = clean.to_owned();
        }
        self.reload_after_write(cx);
        self.toast(
            format!("Renamed saved search to \"{clean}\""),
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn delete_saved_search(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.guard_library_writable(USER_LIBRARY, cx) {
            return;
        }
        if !key.starts_with("MEM") {
            if let Err(e) = delete_saved_search(&*self.db, key) {
                self.toast(
                    "Could not delete saved search",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
            self.services.acknowledge_db_self_write();
        }
        self.saved_search_defs.retain(|s| s.key != key);
        if self.view == LibraryView::SavedSearch(key.to_owned()) {
            self.view = LibraryView::MyLibrary;
        }
        self.reload_after_write(cx);
        self.toast("Deleted saved search", None, ToastKind::Success, cx);
    }

    pub fn card_view_config(&self) -> CardViewConfig {
        CardViewConfig {
            density: self.card_density,
            show_abstract: self.show_card_abstract,
            show_tags: self.show_card_tags,
            tile: self.card_tile_mode,
            fetch_site_icons: self.card_fetch_site_icons,
            show_checkbox: self.show_list_checkboxes,
            show_star: self.show_card_star,
            show_venue: self.show_card_venue,
            show_doi: self.show_card_doi,
            show_citekey: self.show_card_citekey,
            show_icons: self.show_card_icons,
            show_actions: self.show_card_actions,
            show_unread: self.show_unread_dots,
            actions: CardActions {
                primary: self.show_card_action_primary,
                webpage: self.show_card_action_webpage,
                cite: self.show_card_action_cite,
                quick_copy: self.show_card_action_quick_copy,
            },
        }
    }

    pub fn reset_card_defaults(&mut self, cx: &mut Context<Self>) {
        self.restore_card_defaults();
        self.save_prefs_now();
        cx.notify();
    }

    fn restore_card_defaults(&mut self) {
        self.card_density = CardDensity::Comfortable;
        self.card_tile_mode = CardTileMode::default();
        self.card_fetch_site_icons = true;
        self.show_card_tags = true;
        self.show_card_star = true;
        self.show_card_icons = true;
        self.show_card_abstract = false;
        self.show_card_venue = true;
        self.show_card_doi = false;
        self.show_card_citekey = false;
        self.show_card_actions = true;
        self.show_card_action_primary = true;
        self.show_card_action_webpage = true;
        self.show_card_action_cite = true;
        self.show_card_action_quick_copy = false;
        self.show_list_checkboxes = true;
        self.show_unread_dots = true;
    }

    pub fn create_blank_item(&mut self, item_type: &str, cx: &mut Context<Self>) {
        self.create_new_item(item_type, "", cx);
    }

    pub fn create_new_item(&mut self, item_type: &str, title: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let mut map = Map::new();
        map.insert("itemType".into(), json!(item_type));
        map.insert(
            "title".into(),
            json!(if title.trim().is_empty() {
                "Untitled"
            } else {
                title.trim()
            }),
        );
        match create_item(
            &*self.db,
            &map,
            Some(self.library_id),
            CreateItemOptions::default(),
        ) {
            Ok(det) => {
                let key = det
                    .data
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                self.reindex_item(&key);
                if let LibraryView::Collection(ref col_key) = self.view {
                    let _ = zn_db::db::collections::add_items_to_collection(
                        &*self.db,
                        col_key,
                        &[key.clone()],
                    );
                }
                self.services.acknowledge_db_self_write();
                self.reload_all_sync();
                if !key.is_empty() {
                    self.selected_keys = vec![key.clone()];
                    self.primary_selected = Some(key);
                    self.load_selected_detail_sync();
                }
                self.toast("Created item", None, ToastKind::Success, cx);
            }
            Err(e) => {
                self.toast(
                    "Could not create item",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    /// Select an item, ensure the right sidebar is open, jump to its Notes section, and when it
    /// has a single child note open that note directly for viewing/editing.
    pub fn open_item_notes_in_pane(
        &mut self,
        item_key: String,
        item_index: usize,
        cx: &mut Context<Self>,
    ) {
        self.right_open = true;
        self.collapsed_itempane_sections.remove("notes");
        self.select_item(item_key.clone(), item_index, false, false, cx);
        let child_note_keys: Vec<String> = self
            .selected_detail
            .as_ref()
            .map(|detail| {
                detail
                    .children
                    .iter()
                    .filter(|c| c.item_type == "note")
                    .map(|c| c.key.clone())
                    .collect()
            })
            .unwrap_or_default();
        if child_note_keys.len() == 1 {
            self.editing_note_key = child_note_keys.into_iter().next();
        }
        self.active_itempane_section = "notes".into();
        self.pending_section_jump = Some((item_key, "notes".into()));
        cx.notify();
    }

    pub fn create_child_note(&mut self, parent_key: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let mut map = Map::new();
        map.insert("itemType".into(), json!("note"));
        map.insert("parentItem".into(), json!(parent_key));
        map.insert(
            "note".into(),
            json!("<div data-schema-version=\"9\"><p></p></div>"),
        );
        if let Ok(det) = create_item(
            &*self.db,
            &map,
            Some(self.library_id),
            CreateItemOptions::default(),
        ) {
            self.reindex_item(parent_key);
            self.services.acknowledge_db_self_write();
            if let Some(nk) = det.data.get("key").and_then(Value::as_str) {
                self.editing_note_key = Some(nk.to_owned());
            }
            self.reload_items_sync();
            self.load_selected_detail_sync();
            cx.notify();
        }
    }

    pub fn save_note_markdown(&mut self, note_key: &str, markdown: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let html = format!(
            "<div data-schema-version=\"9\">{}</div>",
            zn_notes::markdown_to_html(markdown)
        );
        self.patch_item_field(note_key, "note", Value::String(html), cx);
        self.toast("Note saved", None, ToastKind::Success, cx);
    }

    /// Apply the in-memory UI state updates for items whose `deleted` flag just flipped.
    /// Returns `true` only when an asynchronous reload is still needed to reconcile state that
    /// cannot be derived locally (items entering the active view, active search filter or saved
    /// search, tags pane open on tagged items, partial grouped list, in-flight hydration, active
    /// Duplicates view, or sorting by child counts).
    fn apply_deleted_changes_in_memory(
        &mut self,
        changes: &[DeletedItemChange],
        deleted: bool,
    ) -> bool {
        let mut key_set: HashSet<&str> = HashSet::with_capacity(changes.len());
        let mut top_level_keys: HashSet<&str> = HashSet::new();
        let mut parent_note_deltas: HashMap<&str, i64> = HashMap::new();
        let mut parent_att_deltas: HashMap<&str, i64> = HashMap::new();
        let mut touched_parents: HashSet<&str> = HashSet::new();
        let mut col_deltas: HashMap<&str, i64> = HashMap::new();
        let mut any_top_level = false;
        let mut any_had_tags = false;

        for c in changes {
            key_set.insert(c.key.as_str());
            if c.was_deleted == deleted {
                continue;
            }
            let delta: i64 = if deleted { -1 } else { 1 };
            if c.had_tags {
                any_had_tags = true;
            }
            if let Some(ref pk) = c.parent_key {
                touched_parents.insert(pk.as_str());
                if c.item_type == "note" {
                    *parent_note_deltas.entry(pk.as_str()).or_insert(0) += delta;
                } else if c.item_type == "attachment" {
                    *parent_att_deltas.entry(pk.as_str()).or_insert(0) += delta;
                }
            } else {
                any_top_level = true;
                top_level_keys.insert(c.key.as_str());
                for ck in &c.collections {
                    *col_deltas.entry(ck.as_str()).or_insert(0) += delta;
                }
            }
        }

        if deleted
            && self
                .editing_note_key
                .as_deref()
                .is_some_and(|k| key_set.contains(k))
        {
            self.editing_note_key = None;
        }

        // 1. Update collection item counts in-place (only top-level items affect them).
        if !col_deltas.is_empty() {
            for col in &mut self.collections {
                if let Some(&delta) = col_deltas.get(col.key.as_str()) {
                    col.item_count = (col.item_count + delta).max(0);
                }
            }
        }

        // 2. Update parent note/attachment counts, expanded child cache, and expanded state.
        if !touched_parents.is_empty() {
            let mut remaining = touched_parents.len();
            for item in &mut self.items {
                if !touched_parents.contains(item.key.as_str()) {
                    continue;
                }
                if let Some(&d) = parent_note_deltas.get(item.key.as_str()) {
                    item.note_count = (item.note_count + d).max(0);
                }
                if let Some(&d) = parent_att_deltas.get(item.key.as_str()) {
                    item.attachment_count = (item.attachment_count + d).max(0);
                }
                if item.note_count == 0 && item.attachment_count == 0 {
                    self.expanded_items.remove(&item.key);
                }
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
            for &pk in &touched_parents {
                if deleted {
                    if let Some(children) = self.item_children.get_mut(pk) {
                        children.retain(|ch| !key_set.contains(ch.key.as_str()));
                    }
                } else if self.item_children.contains_key(pk) {
                    if let Ok(Some(det)) = get_item_detail(&*self.db, pk) {
                        self.item_children.insert(pk.to_owned(), det.children);
                    }
                }
            }
        }

        // 3. Remove top-level items leaving the current view immediately.
        let leaving_view = any_top_level
            && ((deleted && self.view != LibraryView::Trash)
                || (!deleted && self.view == LibraryView::Trash));
        let entering_view = any_top_level
            && ((deleted && self.view == LibraryView::Trash)
                || (!deleted && self.view != LibraryView::Trash));
        let mut groups_partial = false;

        if leaving_view {
            let before = self.items.len();
            self.items
                .retain(|it| !top_level_keys.contains(it.key.as_str()));
            let removed = before.saturating_sub(self.items.len()) as i64;
            if removed > 0 {
                self.total_items = (self.total_items - removed).max(0);
            }
            for &k in &top_level_keys {
                self.expanded_items.remove(k);
                self.item_children.remove(k);
            }
            if !self.fulltext_hits.is_empty() {
                let before_ft = self.fulltext_hits.len();
                self.fulltext_hits
                    .retain(|h| !top_level_keys.contains(h.key.as_str()));
                let removed_ft = before_ft.saturating_sub(self.fulltext_hits.len()) as i64;
                if removed_ft > 0 {
                    self.fulltext_total = (self.fulltext_total - removed_ft).max(0);
                }
            }
            if !self.hybrid_search_hits.is_empty() {
                self.hybrid_search_hits
                    .retain(|h| !top_level_keys.contains(h.key.as_str()));
            }
            if !self.groups.is_empty() && removed > 0 {
                if (self.items.len() as i64) >= self.total_items {
                    self.groups = compute_groups_from_items(&self.items, self.group_by);
                } else {
                    groups_partial = true;
                }
            }
        }

        // 4. Keep selected_detail consistent with minimal DB work.
        let selected_action = match self.primary_selected.as_deref() {
            Some(pk)
                if deleted
                    && touched_parents.contains(pk)
                    && self
                        .selected_detail
                        .as_ref()
                        .and_then(|d| d.data.get("key").and_then(Value::as_str))
                        == Some(pk) =>
            {
                Some(true)
            }
            Some(pk) if key_set.contains(pk) || touched_parents.contains(pk) => Some(false),
            _ => None,
        };
        match selected_action {
            Some(true) => {
                if let Some(detail) = self.selected_detail.as_mut() {
                    detail
                        .children
                        .retain(|ch| !key_set.contains(ch.key.as_str()));
                }
            }
            Some(false) => self.load_selected_detail_sync(),
            None => {}
        }

        let duplicates_active = matches!(self.view, LibraryView::Duplicates)
            || matches!(self.open_dialog, Some(ActiveDialog::DuplicateMerge));
        if any_top_level && !duplicates_active {
            self.duplicates_loaded = false;
        }

        #[cfg(not(target_arch = "wasm32"))]
        let hydrating = self.bg_hydrate_rx.is_some();
        #[cfg(target_arch = "wasm32")]
        let hydrating = false;

        let filter_active = !self.filter_query.trim().is_empty();
        let tags_dirty = any_had_tags && (self.tags_section_open || self.tags_loaded);
        let saved_search_view = matches!(self.view, LibraryView::SavedSearch(_));
        let sorted_by_child_count = !touched_parents.is_empty()
            && self.sort_levels.iter().any(|l| {
                matches!(
                    l.key.as_str(),
                    "numNotes" | "numAttachments" | "hasAttachment"
                )
            });

        entering_view
            || filter_active
            || tags_dirty
            || groups_partial
            || (leaving_view && hydrating)
            || (any_top_level && duplicates_active)
            || saved_search_view
            || sorted_by_child_count
    }

    /// Move `keys` to Trash (or restore them) in one transaction, record the undo step and
    /// refresh the search rows of the parents of changed child items. Keys that are missing or in
    /// a read-only library are left out of the result.
    fn write_items_deleted(
        &mut self,
        keys: &[String],
        deleted: bool,
    ) -> zn_base::error::CoreResult<Vec<DeletedItemChange>> {
        let changes = db_set_items_deleted(&*self.db, keys, deleted)?;
        // FTS5 `search` filters `items.deleted = 0` at query time, so flipping `deleted` on a
        // top-level item never changes its FTS row. Only distinct parents of changed child items
        // (notes / attachments) need their aggregated notes/fulltext FTS row refreshed.
        let mut reindex_parents: Vec<String> = Vec::new();
        let mut changed_keys: Vec<String> = Vec::new();
        {
            let mut seen_parents: HashSet<&str> = HashSet::new();
            for c in &changes {
                if c.was_deleted != deleted {
                    changed_keys.push(c.key.clone());
                    if let Some(pk) = &c.parent_key
                        && seen_parents.insert(pk.as_str())
                    {
                        reindex_parents.push(pk.clone());
                    }
                }
            }
        }
        if !changed_keys.is_empty() {
            let n = changed_keys.len();
            let undo_label = if deleted {
                format!("Move {n} item(s) to Trash")
            } else {
                format!("Restore {n} item(s)")
            };
            self.undo_stack.push(
                undo_label,
                crate::undo::UndoAction::TrashToggle {
                    item_keys: changed_keys,
                    trashed: deleted,
                },
            );
        }
        if !reindex_parents.is_empty() {
            self.reindex_items(&reindex_parents);
        }
        self.services.acknowledge_db_self_write();
        Ok(changes)
    }

    pub fn set_items_deleted(&mut self, keys: &[String], deleted: bool, cx: &mut Context<Self>) {
        if keys.is_empty() || !self.guard_writable(cx) {
            return;
        }
        let changes = match self.write_items_deleted(keys, deleted) {
            Ok(changes) if !changes.is_empty() => changes,
            outcome => {
                let detail = match outcome {
                    Err(e) => e.to_string(),
                    Ok(_) => "These items are read-only or no longer exist.".to_owned(),
                };
                self.toast(
                    if deleted {
                        "Could not move to Trash"
                    } else {
                        "Could not restore from Trash"
                    },
                    Some(detail),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        };
        if self.apply_deleted_changes_in_memory(&changes, deleted) {
            self.reload_all_async(cx);
        }
        self.toast(
            if deleted {
                "Moved to Trash"
            } else {
                "Restored from Trash"
            },
            Some(format!("{} item(s)", changes.len())),
            ToastKind::Success,
            cx,
        );
    }


    pub fn set_tag_color(&mut self, tag: &str, color: Option<&str>, cx: &mut Context<Self>) {
        self.set_tag_color_at_slot(tag, color, None, cx);
    }

    pub fn set_tag_color_at_slot(
        &mut self,
        tag: &str,
        color: Option<&str>,
        slot_1_to_9: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_library_writable(USER_LIBRARY, cx) {
            return;
        }
        let mut list: Vec<TagColor> = self.tag_colors.values().cloned().collect();
        list.sort_by_key(|c| c.position);
        list.retain(|c| c.name != tag);
        if let Some(hex) = color {
            let insert_idx = slot_1_to_9
                .filter(|&s| (1..=9).contains(&s))
                .map(|s| (s - 1).min(list.len()))
                .unwrap_or(list.len());
            list.insert(
                insert_idx,
                TagColor {
                    name: tag.to_owned(),
                    color: hex.to_owned(),
                    position: insert_idx,
                },
            );
            for (i, c) in list.iter_mut().enumerate() {
                c.position = i;
            }
        }
        let saved = serde_json::to_value(&list)
            .map_err(|e| e.to_string())
            .and_then(|val| set_tag_colors(&*self.db, &val).map_err(|e| e.to_string()));
        match saved {
            Ok(_) => {
                self.services.acknowledge_db_self_write();
                self.reload_after_write(cx);
            }
            Err(e) => self.toast("Could not save tag colour", Some(e), ToastKind::Error, cx),
        }
    }

    /// Record a collection key as recently used (MRU at index 0, deduplicated, capped at 5).
    pub fn record_recent_collection(&mut self, key: &str) {
        let key = key.trim();
        if key.is_empty() {
            return;
        }
        self.recent_collection_keys.retain(|k| k != key);
        self.recent_collection_keys.insert(0, key.to_owned());
        self.recent_collection_keys
            .truncate(MAX_RECENT_COLLECTIONS);
    }

    /// Return up to 5 recently used collections that exist in the active library as
    /// `(key, "Parent / Child / Name")` full-path entries in most-recent-first order.
    pub fn recent_collections_with_paths(&self) -> Vec<(String, String)> {
        let by_key: HashMap<&str, &Collection> = self
            .collections
            .iter()
            .map(|c| (c.key.as_str(), c))
            .collect();
        let mut out = Vec::with_capacity(MAX_RECENT_COLLECTIONS);
        for key in &self.recent_collection_keys {
            if out.len() >= MAX_RECENT_COLLECTIONS {
                break;
            }
            let Some(col) = by_key.get(key.as_str()) else {
                continue;
            };
            let mut parts = vec![col.name.as_str()];
            let mut cursor = col.parent_key.as_deref();
            let mut visited = HashSet::new();
            visited.insert(col.key.as_str());
            while let Some(parent_key) = cursor {
                if !visited.insert(parent_key) {
                    break;
                }
                let Some(parent) = by_key.get(parent_key) else {
                    break;
                };
                parts.push(parent.name.as_str());
                cursor = parent.parent_key.as_deref();
            }
            parts.reverse();
            out.push((col.key.clone(), parts.join(" / ")));
        }
        out
    }

    /// Record a storage-quota error message (e.g. HTTP 413 during file sync) for banner display.
    pub fn set_storage_quota_exceeded(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        let next = message.and_then(|m| {
            let trimmed = m.trim().to_owned();
            (!trimmed.is_empty()).then_some(trimmed)
        });
        if self.storage_quota_exceeded != next {
            self.storage_quota_exceeded = next;
            cx.notify();
        }
    }

    /// Dismiss the active storage-quota banner.
    pub fn dismiss_storage_quota_banner(&mut self, cx: &mut Context<Self>) {
        if self.storage_quota_exceeded.take().is_some() {
            cx.notify();
        }
    }

    fn group_library_name_for_id(&self, library_id: i64) -> Option<String> {
        if library_id == USER_LIBRARY {
            return None;
        }
        if let Some(lib) = self.libraries.iter().find(|l| l.id == library_id) {
            if lib.library_type == zn_db::db::libraries::LibraryType::Group {
                let name = lib.name.trim();
                return Some(if name.is_empty() {
                    "Shared group library".to_owned()
                } else {
                    name.to_owned()
                });
            }
            return None;
        }
        Some("Shared group library".to_owned())
    }

    fn attachment_library_id(&self, att_key: &str) -> i64 {
        self.db
            .query_rows(
                "SELECT library_id FROM items WHERE key = ?",
                &[zn_base::traits::SqlValue::Text(att_key.to_owned())],
            )
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_i64("library_id")))
            .unwrap_or(self.library_id)
    }

    /// Open a non-executable external attachment with the default app, gating files from shared
    /// group libraries behind `pending_group_attachment_confirm`. Executables/scripts/installers
    /// are always refused immediately by `open_with_default_app`.
    pub fn confirm_or_open_external_attachment(
        &mut self,
        path: &Path,
        att_key: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if zn_ui_theme::platform::is_executable_or_installer_path(path) {
            return self.open_with_default_app(path, cx);
        }
        let library_id = att_key
            .map(|k| self.attachment_library_id(k))
            .unwrap_or(self.library_id);
        if let Some(library_name) = self.group_library_name_for_id(library_id) {
            let filename = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment")
                .to_owned();
            self.pending_group_attachment_confirm = Some(PendingExternalAttachment {
                path: path.to_string_lossy().into_owned(),
                filename,
                library_name,
            });
            cx.notify();
            return false;
        }
        self.open_with_default_app(path, cx)
    }

    /// Launch the pending shared-group external attachment after the user confirms.
    pub fn confirm_pending_external_attachment(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pending) = self.pending_group_attachment_confirm.take() else {
            return false;
        };
        cx.notify();
        self.open_with_default_app(Path::new(&pending.path), cx)
    }

    /// Dismiss the pending shared-group external attachment confirmation without launching it.
    pub fn cancel_pending_external_attachment(&mut self, cx: &mut Context<Self>) {
        if self.pending_group_attachment_confirm.take().is_some() {
            cx.notify();
        }
    }

    /// Open a file with the computer's default app. Programs, scripts and installers are never
    /// launched from here. Shows a plain-language message when the file cannot be opened.
    pub fn open_with_default_app(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let result = if zn_ui_theme::platform::is_executable_or_installer_path(path) {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("This file");
            Err(format!(
                "For your safety, Zinc won't open \"{name}\" automatically because it is a program, script, or installer. Show it in your file manager if you want to run it."
            ))
        } else if let Some(hook) = self.external_open_hook.clone() {
            hook(path)
        } else {
            zn_ui_theme::platform::open_file_with_default_app(path)
        };
        #[cfg(target_arch = "wasm32")]
        let result: Result<(), String> = {
            let _ = path;
            Err("Opening files in another app isn't available in the browser version.".to_owned())
        };
        match result {
            Ok(()) => {
                cx.notify();
                true
            }
            Err(msg) => {
                self.toast("Couldn't open this file", Some(msg), ToastKind::Error, cx);
                false
            }
        }
    }

    /// The local file of attachment `att_key`, without its web address. Reads the item's fields
    /// only when the attachment row records no path.
    pub fn resolve_attachment_path(&self, att_key: &str) -> Option<String> {
        resolve_attachment_path_in(
            self.db(),
            &self.db_path,
            self.attachments_base_dir.as_deref(),
            att_key,
        )
    }

    /// Resolve the local file and web address independently, preserving any recorded values.
    pub fn resolve_attachment_path_and_url(
        &self,
        att_key: &str,
    ) -> (Option<String>, Option<String>) {
        let row =
            get_attachment_with_base(self.db(), att_key, self.attachments_base_dir.as_deref())
                .ok()
                .flatten();
        let (mut path, mut url, stored_candidate) = match row {
            Some(row) => (row.path, row.url, row.link_mode != "linked_url"),
            None => (None, None, false),
        };
        let storage_prefix_name = path
            .as_deref()
            .and_then(|p| p.strip_prefix("storage:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        #[cfg(not(target_arch = "wasm32"))]
        let path_needs_storage_lookup = stored_candidate
            && (path.is_none()
                || storage_prefix_name.is_some()
                || path.as_deref().is_some_and(|p| !Path::new(p).exists()));
        #[cfg(target_arch = "wasm32")]
        let path_needs_storage_lookup = {
            let _ = stored_candidate;
            false
        };

        if (path.is_none() || url.is_none() || path_needs_storage_lookup)
            && let Ok(Some(detail)) = get_item_detail(self.db(), att_key)
        {
            if path_needs_storage_lookup {
                let filename_hint = detail
                    .data
                    .get("filename")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or(storage_prefix_name);
                if let Some(found) = locate_stored_attachment_file(
                    &self.db_path,
                    att_key,
                    filename_hint.as_deref(),
                ) {
                    path = Some(found);
                }
            }
            let field = |name: &str| {
                detail
                    .data
                    .get(name)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };
            path = path.or_else(|| field("path"));
            url = url.or_else(|| field("url"));
        }
        (path, url)
    }

    /// Resolve the best HTTP(S) web address for a snapshot attachment: the attachment's own
    /// recorded `url` first, falling back to its parent item's `url` when absent.
    pub fn resolve_snapshot_url(&self, att_key: &str, parent_item_key: &str) -> Option<String> {
        let valid_http = |raw: Option<String>| -> Option<String> {
            let trimmed = raw?.trim().to_owned();
            let lower = trimmed.to_ascii_lowercase();
            (lower.starts_with("http://") || lower.starts_with("https://")).then_some(trimmed)
        };
        let (_, att_url) = self.resolve_attachment_path_and_url(att_key);
        if let Some(u) = valid_http(att_url) {
            return Some(u);
        }
        if !parent_item_key.is_empty() && parent_item_key != att_key {
            if let Ok(Some(parent)) = get_item_detail(self.db(), parent_item_key) {
                let parent_url = parent
                    .data
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(u) = valid_http(parent_url) {
                    return Some(u);
                }
            }
        }
        None
    }

    pub fn open_attachment_tab(
        &mut self,
        att_key: &str,
        title: &str,
        item_key: &str,
        cx: &mut Context<Self>,
    ) {
        // Ensure reading-view serif families are loaded lazily on first reader tab open.
        zn_ui_theme::ensure_font_family_loaded(cx, "Literata");
        zn_ui_theme::ensure_font_family_loaded(cx, "Source Serif 4");
        if self.reader_tabs.iter().any(|t| t.id == att_key) {
            self.route_activated_tab_in_split(&ActiveTab::Reader(att_key.to_owned()));
            cx.notify();
            return;
        }
        let att =
            get_attachment_with_base(&*self.db, att_key, self.attachments_base_dir.as_deref())
                .ok()
                .flatten();
        let mut file_path = att
            .as_ref()
            .and_then(|a| a.path.clone())
            .filter(|p| !p.trim().is_empty());
        let storage_prefix_name = file_path
            .as_deref()
            .and_then(|p| p.strip_prefix("storage:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        // Saved web pages (and files brought in from other managers) often have no path in the
        // database: their file lives in this library's own `storage/<key>/` folder (or Zotero's
        // `storage/<key>/` folder when synced from Zotero).
        let file_missing = file_path
            .as_deref()
            .map_or(true, |p| !Path::new(p).exists());
        // The recorded file name tells the type apart when the row has neither a path nor a
        // content type.
        let mut filename_hint: Option<String> = storage_prefix_name.clone();
        if file_missing {
            let filename = get_item_detail(&*self.db, att_key)
                .ok()
                .flatten()
                .and_then(|d| {
                    d.data
                        .get("filename")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .or(storage_prefix_name);
            if let Some(found) =
                locate_stored_attachment_file(&self.db_path, att_key, filename.as_deref())
            {
                file_path = Some(found);
            }
            filename_hint = filename;
        }
        let stored_type = att
            .as_ref()
            .and_then(|a| a.content_type.clone())
            .unwrap_or_default();
        let type_hint_path: Option<String> = file_path.clone().or(filename_hint);
        let kind =
            crate::attachment_kind::classify_attachment(&stored_type, type_hint_path.as_deref());

        // Only PDFs, e-books, saved pages and images open inside Zinc; everything else goes to
        // the computer's default app.
        #[cfg(not(target_arch = "wasm32"))]
        let file_exists = file_path.as_deref().is_some_and(|p| Path::new(p).exists());
        #[cfg(target_arch = "wasm32")]
        {
            if kind == crate::attachment_kind::AttachmentKind::Pdf
                && !file_path.as_deref().is_some_and(|p| p.starts_with("mem://"))
            {
                file_path = Some(att_key.to_owned());
            }
        }
        #[cfg(target_arch = "wasm32")]
        let file_exists = true;
        if kind != crate::attachment_kind::AttachmentKind::Web && !file_exists {
            if self.is_demo && kind == crate::attachment_kind::AttachmentKind::Pdf {
                // Placeholder article for demo items that have no file of their own.
                file_path = find_sample_pdf();
            } else {
                let expected = file_path
                    .clone()
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(|| {
                        Path::new(&self.db_path)
                            .parent()
                            .map(|d| d.join("storage").join(att_key))
                            .unwrap_or_else(|| PathBuf::from("storage").join(att_key))
                            .to_string_lossy()
                            .into_owned()
                    });
                self.toast(
                    "File not found",
                    Some(format!(
                        "Zinc could not find this file. It should be at: {expected}"
                    )),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        }
        // When a web snapshot has no local file on disk (e.g. unsynced or stale `storage:` path),
        // clear the dead path so the web tab falls back to its recorded URL instead of asking the
        // local reader endpoint to serve a missing file.
        if kind == crate::attachment_kind::AttachmentKind::Web && !file_exists {
            file_path = None;
        }
        if kind == crate::attachment_kind::AttachmentKind::External {
            if let Some(path) = file_path.as_deref() {
                self.confirm_or_open_external_attachment(Path::new(path), Some(att_key), cx);
            }
            return;
        }
        let content_type = if kind == crate::attachment_kind::AttachmentKind::Image {
            crate::attachment_kind::image_mime_for(&stored_type, type_hint_path.as_deref())
                .unwrap_or("image/png")
                .to_owned()
        } else {
            Some(stored_type.clone())
                .filter(|c| !c.trim().is_empty())
                .or_else(|| {
                    type_hint_path
                        .as_deref()
                        .and_then(|p| Path::new(p).extension())
                        .and_then(|e| e.to_str())
                        .and_then(|e| match e.to_ascii_lowercase().as_str() {
                            "html" | "htm" => Some("text/html".to_owned()),
                            "xhtml" | "xht" => Some("application/xhtml+xml".to_owned()),
                            "mhtml" | "mht" => Some("multipart/related".to_owned()),
                            "epub" => Some("application/epub+zip".to_owned()),
                            _ => None,
                        })
                })
                .unwrap_or_else(|| "application/pdf".into())
        };
        self.reader_tabs.push(ReaderTabInfo {
            id: att_key.to_owned(),
            item_key: item_key.to_owned(),
            title: title.to_owned(),
            file_path,
            content_type,
        });
        let tab_ref = ActiveTab::Reader(att_key.to_owned());
        self.sync_tab_strip_order();
        if !self.tab_strip_order.contains(&tab_ref) {
            self.tab_strip_order.push(tab_ref.clone());
        }
        self.route_activated_tab_in_split(&tab_ref);
        cx.notify();
    }

    pub fn close_reader_tab(&mut self, att_key: &str, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.institutional_pdf.remove_tab(att_key);
        let closed = ActiveTab::Reader(att_key.to_owned());
        let was_active = self.active_tab == closed;
        let closed_info = self.reader_tabs.iter().find(|t| t.id == att_key).cloned();
        if let Some(info) = closed_info {
            let parent_key = info.item_key.clone();
            self.push_closed_tab(ClosedTabEntry {
                tab: closed.clone(),
                title: info.title.clone(),
                reader_info: Some(info),
                note_info: None,
                library_info: None,
            });
            self.reader_tabs.retain(|t| t.id != att_key);
            if !self.reader_tabs.iter().any(|t| t.item_key == parent_key) {
                self.reader_tab_page_labels.remove(&parent_key);
            }
        } else {
            self.reader_tabs.retain(|t| t.id != att_key);
        }
        self.pinned_tabs.remove(&closed);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::Reader(id) if id == att_key));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        cx.notify();
    }

    /// Reconciles `tab_strip_order` with live tabs (`ActiveTab::Library` is always live, along
    /// with `reader_tabs`, `note_tabs`, `new_tabs`, and `settings_open`) in user-reordered order.
    pub fn all_tabs_in_order(&self) -> Vec<ActiveTab> {
        let mut live: Vec<ActiveTab> = Vec::new();
        for tab in &self.tab_strip_order {
            let exists = match tab {
                ActiveTab::Library => true,
                ActiveTab::Reader(id) => self.reader_tabs.iter().any(|t| t.id == *id),
                ActiveTab::Note(id) => self.note_tabs.iter().any(|t| t.id == *id),
                ActiveTab::NewTab(id) => self.new_tabs.iter().any(|t| t == id),
                ActiveTab::Settings => self.settings_open,
            };
            if exists && !live.contains(tab) {
                live.push(tab.clone());
            }
        }
        if !live.contains(&ActiveTab::Library) {
            live.insert(0, ActiveTab::Library);
        }
        for t in &self.reader_tabs {
            let tab = ActiveTab::Reader(t.id.clone());
            if !live.contains(&tab) {
                live.push(tab);
            }
        }
        for t in &self.note_tabs {
            let tab = ActiveTab::Note(t.id.clone());
            if !live.contains(&tab) {
                live.push(tab);
            }
        }
        for id in &self.new_tabs {
            let tab = ActiveTab::NewTab(id.clone());
            if !live.contains(&tab) {
                live.push(tab);
            }
        }
        if self.settings_open && !live.contains(&ActiveTab::Settings) {
            live.push(ActiveTab::Settings);
        }
        if !self.pinned_tabs.is_empty() {
            live.sort_by_key(|tab| !self.pinned_tabs.contains(tab));
        }
        live
    }

    /// Reconciles live closable tabs (`reader_tabs`, `note_tabs`, `new_tabs`, and `settings_open`)
    /// in user-reordered order, excluding `ActiveTab::Library`.
    pub fn closable_tabs_in_order(&self) -> Vec<ActiveTab> {
        self.all_tabs_in_order()
            .into_iter()
            .filter(|t| *t != ActiveTab::Library)
            .collect()
    }

    fn sync_tab_strip_order(&mut self) {
        self.tab_strip_order = self.all_tabs_in_order();
    }

    /// Reorder any open tab (including `ActiveTab::Library`) before or after `target` in the top tab strip.
    pub fn reorder_tab(
        &mut self,
        dragged: &ActiveTab,
        target: &ActiveTab,
        place_after: bool,
        cx: &mut Context<Self>,
    ) {
        if dragged == target {
            return;
        }
        self.sync_tab_strip_order();
        let Some(from_idx) = self.tab_strip_order.iter().position(|t| t == dragged) else {
            return;
        };
        if !self.tab_strip_order.iter().any(|t| t == target) {
            return;
        }
        let item = self.tab_strip_order.remove(from_idx);
        let Some(target_idx) = self.tab_strip_order.iter().position(|t| t == target) else {
            self.tab_strip_order.push(item);
            return;
        };
        let insert_idx = if place_after {
            target_idx + 1
        } else {
            target_idx
        };
        self.tab_strip_order.insert(insert_idx, item);

        // Keep `reader_tabs` and `note_tabs` in matching relative order for any consumers iterating them.
        let mut new_readers = Vec::with_capacity(self.reader_tabs.len());
        for tab in &self.tab_strip_order {
            if let ActiveTab::Reader(id) = tab {
                if let Some(pos) = self.reader_tabs.iter().position(|r| r.id == *id) {
                    new_readers.push(self.reader_tabs.remove(pos));
                }
            }
        }
        new_readers.append(&mut self.reader_tabs);
        self.reader_tabs = new_readers;

        let mut new_notes = Vec::with_capacity(self.note_tabs.len());
        for tab in &self.tab_strip_order {
            if let ActiveTab::Note(id) = tab {
                if let Some(pos) = self.note_tabs.iter().position(|n| n.id == *id) {
                    new_notes.push(self.note_tabs.remove(pos));
                }
            }
        }
        new_notes.append(&mut self.note_tabs);
        self.note_tabs = new_notes;

        cx.notify();
    }

    /// True if `tab` is currently visible (either the active tab or one of the two split panes).
    pub fn is_tab_visible(&self, tab: &ActiveTab) -> bool {
        self.active_tab == *tab
            || self
                .tab_split
                .as_ref()
                .is_some_and(|s| s.primary == *tab || s.secondary == *tab)
    }

    /// Activate `tab`, updating split pane focus or replacing the focused pane when split is active.
    pub fn select_tab(&mut self, tab: ActiveTab, cx: &mut Context<Self>) {
        self.route_activated_tab_in_split(&tab);
        cx.notify();
    }

    /// Move focus to `pane` within the active 2-pane split tab view.
    pub fn focus_split_pane(&mut self, pane: SplitTabPane, cx: &mut Context<Self>) {
        if let Some(ref mut split) = self.tab_split {
            split.focused = pane;
            self.active_tab = match pane {
                SplitTabPane::Primary => split.primary.clone(),
                SplitTabPane::Secondary => split.secondary.clone(),
            };
            cx.notify();
        }
    }

    /// Enter, update, or toggle a 2-pane split tab view (strictly two distinct open tabs max).
    pub fn toggle_or_set_split(
        &mut self,
        orientation: SplitTabOrientation,
        companion: Option<ActiveTab>,
        cx: &mut Context<Self>,
    ) {
        if let Some(comp) = companion {
            let primary = self.active_tab.clone();
            if comp == primary {
                self.toggle_or_set_split(orientation, None, cx);
                return;
            }
            let ratio = self.tab_split.as_ref().map(|s| s.ratio).unwrap_or(0.5);
            self.tab_split = Some(TabSplitState {
                orientation,
                primary,
                secondary: comp.clone(),
                focused: SplitTabPane::Secondary,
                ratio,
            });
            self.active_tab = comp;
            cx.notify();
            return;
        }
        if let Some(current_orientation) = self.tab_split.as_ref().map(|s| s.orientation) {
            if current_orientation == orientation {
                self.close_tab_split(cx);
            } else if let Some(ref mut split) = self.tab_split {
                split.orientation = orientation;
                cx.notify();
            }
            return;
        }
        let primary = self.active_tab.clone();
        let secondary = match self
            .all_tabs_in_order()
            .into_iter()
            .rev()
            .find(|t| *t != primary)
        {
            Some(t) => t,
            None => {
                let id = format!("newtab-{}", self.next_new_tab_seq);
                self.next_new_tab_seq = self.next_new_tab_seq.saturating_add(1);
                self.sync_tab_strip_order();
                self.new_tabs.push(id.clone());
                let nt = ActiveTab::NewTab(id);
                self.tab_strip_order.push(nt.clone());
                nt
            }
        };
        self.tab_split = Some(TabSplitState {
            orientation,
            primary,
            secondary: secondary.clone(),
            focused: SplitTabPane::Secondary,
            ratio: 0.5,
        });
        self.active_tab = secondary;
        cx.notify();
    }

    /// Update the primary pane size fraction in the active split view (clamped to `0.20..=0.80`).
    pub fn set_split_ratio(&mut self, ratio: f32, cx: &mut Context<Self>) {
        if !ratio.is_finite() {
            return;
        }
        let clamped = ratio.clamp(0.20, 0.80);
        if let Some(ref mut split) = self.tab_split {
            if (split.ratio - clamped).abs() > 0.001 {
                split.ratio = clamped;
                cx.notify();
            }
        }
    }

    /// Swap the primary and secondary panes while keeping the same tab focused.
    pub fn swap_split_panes(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mut split) = self.tab_split {
            std::mem::swap(&mut split.primary, &mut split.secondary);
            split.focused = match split.focused {
                SplitTabPane::Primary => SplitTabPane::Secondary,
                SplitTabPane::Secondary => SplitTabPane::Primary,
            };
            cx.notify();
        }
    }

    /// Exit split tab view, keeping the focused pane's tab active.
    pub fn close_tab_split(&mut self, cx: &mut Context<Self>) {
        if let Some(split) = self.tab_split.take() {
            self.active_tab = match split.focused {
                SplitTabPane::Primary => split.primary,
                SplitTabPane::Secondary => split.secondary,
            };
            cx.notify();
        }
    }

    /// Exit split tab view by dismissing `pane`, keeping the surviving pane active.
    pub fn close_split_pane(&mut self, pane: SplitTabPane, cx: &mut Context<Self>) {
        if let Some(split) = self.tab_split.take() {
            self.active_tab = match pane {
                SplitTabPane::Primary => split.secondary,
                SplitTabPane::Secondary => split.primary,
            };
            cx.notify();
        }
    }

    fn reconcile_tab_split_after_close(&mut self, closed: &ActiveTab) -> bool {
        let Some(split) = self.tab_split.take() else {
            return false;
        };
        if split.primary == *closed {
            self.active_tab = split.secondary;
            true
        } else if split.secondary == *closed {
            self.active_tab = split.primary;
            true
        } else {
            self.tab_split = Some(split);
            false
        }
    }

    fn replace_tab_in_split(&mut self, old: &ActiveTab, new: &ActiveTab) {
        let Some(mut split) = self.tab_split.take() else {
            return;
        };
        if split.primary == *old {
            if split.secondary == *new {
                self.active_tab = new.clone();
                return;
            }
            split.primary = new.clone();
            if split.focused == SplitTabPane::Primary {
                self.active_tab = new.clone();
            }
        } else if split.secondary == *old {
            if split.primary == *new {
                self.active_tab = new.clone();
                return;
            }
            split.secondary = new.clone();
            if split.focused == SplitTabPane::Secondary {
                self.active_tab = new.clone();
            }
        }
        self.tab_split = Some(split);
    }

    fn route_activated_tab_in_split(&mut self, tab: &ActiveTab) {
        if let Some(ref mut split) = self.tab_split {
            if split.primary == *tab {
                split.focused = SplitTabPane::Primary;
            } else if split.secondary == *tab {
                split.focused = SplitTabPane::Secondary;
            } else {
                match split.focused {
                    SplitTabPane::Primary => split.primary = tab.clone(),
                    SplitTabPane::Secondary => split.secondary = tab.clone(),
                }
            }
        }
        self.active_tab = tab.clone();
    }

    /// Open a fresh New Tab start page (PDF Reader / Full-Screen Note Editor launcher).
    pub fn open_new_tab(&mut self, cx: &mut Context<Self>) -> String {
        let id = format!("newtab-{}", self.next_new_tab_seq);
        self.next_new_tab_seq = self.next_new_tab_seq.saturating_add(1);
        self.sync_tab_strip_order();
        self.new_tabs.push(id.clone());
        let tab = ActiveTab::NewTab(id.clone());
        self.tab_strip_order.push(tab.clone());
        self.route_activated_tab_in_split(&tab);
        cx.notify();
        id
    }

    pub fn close_new_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        let closed = ActiveTab::NewTab(id.to_owned());
        let was_active = self.active_tab == closed;
        if self.new_tabs.iter().any(|t| t == id) {
            self.push_closed_tab(ClosedTabEntry {
                tab: closed.clone(),
                title: "New Tab".to_owned(),
                reader_info: None,
                note_info: None,
                library_info: None,
            });
        }
        self.pinned_tabs.remove(&closed);
        self.new_tabs.retain(|t| t != id);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::NewTab(tid) if tid == id));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        cx.notify();
    }

    /// Open an existing note in a full-screen Note Editor/Reader tab, optionally replacing a
    /// New Tab slot in place.
    pub fn open_note_tab(
        &mut self,
        note_key: &str,
        title: &str,
        parent_key: Option<String>,
        replace_new_tab: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.sync_tab_strip_order();
        let tab = ActiveTab::Note(note_key.to_owned());
        let clean_title = if title.trim().is_empty() {
            "Untitled Note".to_owned()
        } else {
            title.trim().to_owned()
        };
        if let Some(existing) = self.note_tabs.iter_mut().find(|n| n.id == note_key) {
            existing.title = clean_title;
            if parent_key.is_some() {
                existing.parent_key = parent_key;
            }
            if let Some(nt_id) = replace_new_tab {
                let old_nt = ActiveTab::NewTab(nt_id.to_owned());
                self.new_tabs.retain(|t| t != nt_id);
                self.tab_strip_order.retain(|t| *t != old_nt);
                self.replace_tab_in_split(&old_nt, &tab);
            }
            self.route_activated_tab_in_split(&tab);
            cx.notify();
            return;
        }
        self.note_tabs.push(NoteTabInfo {
            id: note_key.to_owned(),
            parent_key,
            title: clean_title,
        });
        if let Some(nt_id) = replace_new_tab {
            let old_nt = ActiveTab::NewTab(nt_id.to_owned());
            self.new_tabs.retain(|t| t != nt_id);
            if let Some(slot) = self.tab_strip_order.iter_mut().find(|t| **t == old_nt) {
                *slot = tab.clone();
            } else {
                self.tab_strip_order.push(tab.clone());
            }
            self.replace_tab_in_split(&old_nt, &tab);
        } else {
            self.tab_strip_order.push(tab.clone());
        }
        self.route_activated_tab_in_split(&tab);
        cx.notify();
    }

    pub fn update_note_tab_title(&mut self, note_key: &str, title: &str, cx: &mut Context<Self>) {
        let clean = if title.trim().is_empty() {
            "Untitled Note".to_owned()
        } else {
            title.trim().to_owned()
        };
        if let Some(t) = self.note_tabs.iter_mut().find(|n| n.id == note_key) {
            if t.title != clean {
                t.title = clean;
                cx.notify();
            }
        }
    }

    pub fn close_note_tab(&mut self, note_key: &str, cx: &mut Context<Self>) {
        let closed = ActiveTab::Note(note_key.to_owned());
        let was_active = self.active_tab == closed;
        if let Some(info) = self.note_tabs.iter().find(|t| t.id == note_key).cloned() {
            self.push_closed_tab(ClosedTabEntry {
                tab: closed.clone(),
                title: info.title.clone(),
                reader_info: None,
                note_info: Some(info),
                library_info: None,
            });
        }
        self.pinned_tabs.remove(&closed);
        self.note_tabs.retain(|t| t.id != note_key);
        self.tab_strip_order
            .retain(|t| !matches!(t, ActiveTab::Note(id) if id == note_key));
        if !self.reconcile_tab_split_after_close(&closed) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        cx.notify();
    }

    /// Create a fresh standalone note in the active library and open it in a full-screen Note tab.
    pub fn create_and_open_note_tab(
        &mut self,
        initial_title: Option<&str>,
        replace_new_tab: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if !self.guard_writable(cx) {
            return None;
        }
        let heading = initial_title.map(str::trim).filter(|s| !s.is_empty());
        let html = if let Some(h) = heading {
            let escaped = h
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!("<div data-schema-version=\"9\"><h1>{escaped}</h1><p></p></div>")
        } else {
            "<div data-schema-version=\"9\"><p></p></div>".to_owned()
        };
        let mut map = Map::new();
        map.insert("itemType".into(), json!("note"));
        map.insert("note".into(), Value::String(html));
        let Ok(det) = create_item(
            &*self.db,
            &map,
            Some(self.library_id),
            CreateItemOptions::default(),
        ) else {
            self.upsert_toast(None, "Could not create note.", None, ToastKind::Error, cx);
            return None;
        };
        let key = det
            .data
            .get("key")
            .and_then(Value::as_str)
            .map(str::to_owned)?;
        self.reindex_item(&key);
        self.services.acknowledge_db_self_write();
        self.reload_items_sync();
        let tab_title = heading.unwrap_or("Untitled Note");
        self.open_note_tab(&key, tab_title, None, replace_new_tab, cx);
        Some(key)
    }

    /// Open a PDF / document attachment in a Reader tab, replacing a New Tab slot in place.
    pub fn open_attachment_replacing_new_tab(
        &mut self,
        att_key: &str,
        title: &str,
        item_key: &str,
        replace_new_tab: &str,
        cx: &mut Context<Self>,
    ) {
        self.sync_tab_strip_order();
        let old_nt = ActiveTab::NewTab(replace_new_tab.to_owned());
        let new_tab = ActiveTab::Reader(att_key.to_owned());
        let already_open = self.reader_tabs.iter().any(|t| t.id == att_key);
        let new_tab_pos = self.tab_strip_order.iter().position(|t| *t == old_nt);
        let prev_split = self.tab_split.clone();
        self.open_attachment_tab(att_key, title, item_key, cx);
        // Only remove/replace the NewTab if the attachment actually opened as a reader tab
        // (external attachments open in the OS app and leave `reader_tabs` unchanged).
        if self.reader_tabs.iter().any(|t| t.id == att_key) {
            self.new_tabs.retain(|t| t != replace_new_tab);
            if already_open {
                self.tab_strip_order.retain(|t| *t != old_nt);
            } else if let Some(pos) = new_tab_pos {
                self.tab_strip_order.retain(|t| *t != new_tab);
                if let Some(slot) = self.tab_strip_order.get_mut(pos) {
                    *slot = new_tab.clone();
                } else {
                    self.tab_strip_order.push(new_tab.clone());
                }
            }
            self.tab_split = prev_split;
            self.replace_tab_in_split(&old_nt, &new_tab);
            self.route_activated_tab_in_split(&new_tab);
            cx.notify();
        }
    }

    /// Query recent readable PDFs/documents and notes in the current library for the New Tab page.
    pub fn list_recent_pdfs_and_notes(
        &self,
        query: &str,
        limit: usize,
    ) -> (Vec<NewTabPdfEntry>, Vec<NewTabNoteEntry>) {
        let q = query.trim().to_ascii_lowercase();
        let cap = limit.max(1);
        let mut pdfs = Vec::new();
        let mut notes = Vec::new();

        // 1. Readable attachments (PDF, EPUB, HTML snapshots, images) joined with parent title/meta.
        let pdf_sql = "SELECT a.item_key AS att_key,
                              COALESCE(ai.parent_key, a.item_key) AS item_key,
                              COALESCE(NULLIF(pi.title, ''), NULLIF(ai.title, ''), a.item_key) AS title,
                              COALESCE(pi.creators_summary, '') AS creators,
                              pi.year AS year,
                              COALESCE(a.content_type, '') AS content_type,
                              a.path AS path
                       FROM attachments a
                       JOIN items ai ON ai.key = a.item_key
                       LEFT JOIN items pi ON pi.key = ai.parent_key
                       WHERE ai.deleted = 0
                         AND ai.library_id = ?
                         AND (pi.key IS NULL OR pi.deleted = 0)
                         AND (
                             lower(COALESCE(a.content_type, '')) LIKE '%pdf%'
                             OR lower(COALESCE(a.content_type, '')) LIKE '%epub%'
                             OR lower(COALESCE(a.content_type, '')) LIKE '%html%'
                             OR lower(COALESCE(a.path, '')) LIKE '%.pdf'
                             OR lower(COALESCE(a.path, '')) LIKE '%.epub'
                         )
                       ORDER BY COALESCE(pi.date_modified, ai.date_modified) DESC
                       LIMIT 200";
        if let Ok(rows) = self
            .db
            .query_rows(pdf_sql, &[zn_base::traits::SqlValue::Integer(self.library_id)])
        {
            for row in rows {
                let att_key = row.get_str("att_key").unwrap_or("").to_owned();
                if att_key.is_empty() {
                    continue;
                }
                let item_key = row.get_str("item_key").unwrap_or(&att_key).to_owned();
                let title = row.get_str("title").unwrap_or(&att_key).to_owned();
                let creators = row.get_str("creators").unwrap_or("");
                let year = row.get_i64("year");
                let subtitle = match (creators.is_empty(), year) {
                    (false, Some(y)) => format!("{creators} · {y}"),
                    (false, None) => creators.to_owned(),
                    (true, Some(y)) => y.to_string(),
                    (true, None) => String::new(),
                };
                if !q.is_empty()
                    && !title.to_ascii_lowercase().contains(&q)
                    && !subtitle.to_ascii_lowercase().contains(&q)
                {
                    continue;
                }
                let content_type = row
                    .get_str("content_type")
                    .filter(|s| !s.is_empty())
                    .unwrap_or("application/pdf")
                    .to_owned();
                let file_path = row
                    .get_str("path")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                pdfs.push(NewTabPdfEntry {
                    att_key,
                    item_key,
                    title,
                    subtitle,
                    content_type,
                    file_path,
                });
                if pdfs.len() >= cap {
                    break;
                }
            }
        }

        // 2. Standalone and child notes ordered by date_modified DESC.
        let note_sql = "SELECT n.key AS note_key,
                               n.parent_key AS parent_key,
                               COALESCE(n.title, '') AS title,
                               COALESCE(json_extract(n.data, '$.note'), '') AS note_html,
                               COALESCE(pi.title, '') AS parent_title,
                               COALESCE(n.date_modified, n.date_added, '') AS date_modified
                        FROM items n
                        LEFT JOIN items pi ON pi.key = n.parent_key
                        WHERE n.item_type = 'note'
                          AND n.deleted = 0
                          AND n.library_id = ?
                          AND (pi.key IS NULL OR pi.deleted = 0)
                        ORDER BY n.date_modified DESC
                        LIMIT 200";
        if let Ok(rows) = self
            .db
            .query_rows(note_sql, &[zn_base::traits::SqlValue::Integer(self.library_id)])
        {
            for row in rows {
                let note_key = row.get_str("note_key").unwrap_or("").to_owned();
                if note_key.is_empty() {
                    continue;
                }
                let parent_key = row
                    .get_str("parent_key")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let parent_title = row
                    .get_str("parent_title")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let raw_html = row.get_str("note_html").unwrap_or("");
                let plain = strip_note_html_preview(raw_html);
                let mut lines = plain.lines().map(str::trim).filter(|l| !l.is_empty());
                let first_line = lines.next().unwrap_or("");
                let stored_title = row.get_str("title").unwrap_or("").trim();
                let title = if !stored_title.is_empty() {
                    stored_title.to_owned()
                } else if !first_line.is_empty() {
                    first_line.chars().take(80).collect()
                } else {
                    "Untitled Note".to_owned()
                };
                let snippet: String = lines
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(140)
                    .collect();
                if !q.is_empty()
                    && !title.to_ascii_lowercase().contains(&q)
                    && !plain.to_ascii_lowercase().contains(&q)
                    && !parent_title
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q)
                {
                    continue;
                }
                let date_modified = row.get_str("date_modified").unwrap_or("").to_owned();
                notes.push(NewTabNoteEntry {
                    note_key,
                    parent_key,
                    title,
                    snippet,
                    parent_title,
                    date_modified,
                });
                if notes.len() >= cap {
                    break;
                }
            }
        }

        (pdfs, notes)
    }

    pub fn open_settings(&mut self, section: Option<&str>, cx: &mut Context<Self>) {
        // Ensure all bundled UI font choices are available when Appearance settings open.
        zn_ui_theme::register_bundled_fonts(cx);
        self.settings_open = true;
        if let Some(s) = section {
            self.settings_section = s.to_owned();
        }
        self.service_status.translator_count = self.translators.count();
        if is_cite_section(&self.settings_section) {
            self.ensure_cite_preview(cx);
        }
        self.sync_tab_strip_order();
        if !self.tab_strip_order.contains(&ActiveTab::Settings) {
            self.tab_strip_order.push(ActiveTab::Settings);
        }
        self.route_activated_tab_in_split(&ActiveTab::Settings);
        cx.notify();
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        let was_active = self.active_tab == ActiveTab::Settings;
        if self.settings_open {
            self.push_closed_tab(ClosedTabEntry {
                tab: ActiveTab::Settings,
                title: "Settings".to_owned(),
                reader_info: None,
                note_info: None,
                library_info: None,
            });
        }
        self.pinned_tabs.remove(&ActiveTab::Settings);
        self.settings_open = false;
        self.tab_strip_order.retain(|t| *t != ActiveTab::Settings);
        if !self.reconcile_tab_split_after_close(&ActiveTab::Settings) && was_active {
            self.active_tab = ActiveTab::Library;
        }
        cx.notify();
    }

    // ------------------------------------------------------------------ tab pinning, closed history, switcher, new window, extra library tabs

    fn push_closed_tab(&mut self, entry: ClosedTabEntry) {
        const MAX_CLOSED_TAB_HISTORY: usize = 25;
        if self.closed_tab_history.len() >= MAX_CLOSED_TAB_HISTORY {
            let overflow = self.closed_tab_history.len() + 1 - MAX_CLOSED_TAB_HISTORY;
            self.closed_tab_history.drain(0..overflow);
        }
        self.closed_tab_history.push(entry);
    }

    /// Pin or unpin `tab`, keeping pinned tabs stably sorted to the front of `tab_strip_order`.
    pub fn toggle_pin_tab(&mut self, tab: &ActiveTab, cx: &mut Context<Self>) {
        if !self.pinned_tabs.remove(tab) {
            self.pinned_tabs.insert(tab.clone());
        }
        self.sync_tab_strip_order();
        cx.notify();
    }

    /// Reopen the most recently closed tab from `closed_tab_history` (`Ctrl+Shift+T`).
    pub fn reopen_closed_tab(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.closed_tab_history.pop() else {
            return false;
        };
        match entry.tab {
            ActiveTab::Reader(id) => {
                if let Some(info) = entry.reader_info {
                    let tab = ActiveTab::Reader(info.id.clone());
                    if !self.reader_tabs.iter().any(|t| t.id == info.id) {
                        self.reader_tabs.push(info);
                    }
                    self.sync_tab_strip_order();
                    self.route_activated_tab_in_split(&tab);
                    cx.notify();
                    return true;
                }
                let tab = ActiveTab::Reader(id);
                if self.reader_tabs.iter().any(|t| ActiveTab::Reader(t.id.clone()) == tab) {
                    self.route_activated_tab_in_split(&tab);
                    cx.notify();
                    return true;
                }
                false
            }
            ActiveTab::Note(id) => {
                if let Some(info) = entry.note_info {
                    let tab = ActiveTab::Note(info.id.clone());
                    if !self.note_tabs.iter().any(|t| t.id == info.id) {
                        self.note_tabs.push(info);
                    }
                    self.sync_tab_strip_order();
                    self.route_activated_tab_in_split(&tab);
                    cx.notify();
                    return true;
                }
                let tab = ActiveTab::Note(id);
                if self.note_tabs.iter().any(|t| ActiveTab::Note(t.id.clone()) == tab) {
                    self.route_activated_tab_in_split(&tab);
                    cx.notify();
                    return true;
                }
                false
            }
            ActiveTab::NewTab(id) => {
                if !self.new_tabs.contains(&id) {
                    self.new_tabs.push(id.clone());
                }
                let tab = ActiveTab::NewTab(id);
                self.sync_tab_strip_order();
                self.route_activated_tab_in_split(&tab);
                cx.notify();
                true
            }
            ActiveTab::Settings => {
                self.open_settings(None, cx);
                true
            }
            ActiveTab::Library => {
                if let Some(info) = entry.library_info {
                    let id = info.id.clone();
                    if !self.extra_library_tabs.iter().any(|t| t.id == id) {
                        self.extra_library_tabs.push(info);
                    }
                    self.activate_library_tab(Some(&id), cx);
                    true
                } else {
                    self.route_activated_tab_in_split(&ActiveTab::Library);
                    cx.notify();
                    true
                }
            }
        }
    }

    pub fn open_tabs_switcher(&mut self, cx: &mut Context<Self>) {
        if !self.tabs_switcher_open {
            self.tabs_switcher_open = true;
            cx.notify();
        }
    }

    pub fn close_tabs_switcher(&mut self, cx: &mut Context<Self>) {
        if self.tabs_switcher_open {
            self.tabs_switcher_open = false;
            cx.notify();
        }
    }

    pub fn request_new_window(&mut self, cx: &mut Context<Self>) {
        self.pending_new_window_request = true;
        cx.notify();
    }

    pub fn take_pending_new_window_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_new_window_request)
    }

    fn library_tab_title(&self, library_id: i64, view: &LibraryView) -> String {
        match view {
            LibraryView::MyLibrary => self
                .libraries
                .iter()
                .find(|l| l.id == library_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "My Library".to_owned()),
            LibraryView::Unfiled => "Unfiled Items".to_owned(),
            LibraryView::Publications => "My Publications".to_owned(),
            LibraryView::Trash => "Trash".to_owned(),
            LibraryView::Duplicates => "Duplicate Items".to_owned(),
            LibraryView::Collection(k) => self
                .collections
                .iter()
                .find(|c| c.key == *k)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| "Collection".to_owned()),
            LibraryView::SavedSearch(k) => self
                .saved_searches
                .iter()
                .find(|s| s.key == *k)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Saved Search".to_owned()),
        }
    }

    /// Open an additional Library tab scoped to `(library_id, view)` and activate it.
    pub fn open_library_tab(
        &mut self,
        library_id: i64,
        view: LibraryView,
        title: String,
        cx: &mut Context<Self>,
    ) -> String {
        let id = format!("libtab-{}", self.next_library_tab_seq);
        self.next_library_tab_seq = self.next_library_tab_seq.saturating_add(1);
        let clean_title = if title.trim().is_empty() {
            self.library_tab_title(library_id, &view)
        } else {
            title.trim().to_owned()
        };
        self.extra_library_tabs.push(LibraryTabInfo {
            id: id.clone(),
            title: clean_title,
            library_id,
            view,
        });
        self.activate_library_tab(Some(&id), cx);
        id
    }

    /// Close an extra Library tab by `id` and record it in `closed_tab_history`.
    pub fn close_library_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(pos) = self.extra_library_tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let info = self.extra_library_tabs.remove(pos);
        self.push_closed_tab(ClosedTabEntry {
            tab: ActiveTab::Library,
            title: info.title.clone(),
            reader_info: None,
            note_info: None,
            library_info: Some(info),
        });
        if self.active_library_tab_id.as_deref() == Some(id) {
            let next = self.extra_library_tabs.last().map(|t| t.id.clone());
            self.activate_library_tab(next.as_deref(), cx);
        } else {
            cx.notify();
        }
    }

    /// Activate an extra Library tab by `id`, or the primary `ActiveTab::Library` when `None`.
    pub fn activate_library_tab(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        match id {
            Some(target_id) => {
                if let Some(info) = self
                    .extra_library_tabs
                    .iter()
                    .find(|t| t.id == target_id)
                    .cloned()
                {
                    self.active_library_tab_id = Some(info.id);
                    self.switch_library(info.library_id, info.view, cx);
                }
            }
            None => {
                self.active_library_tab_id = None;
                self.route_activated_tab_in_split(&ActiveTab::Library);
                cx.notify();
            }
        }
    }

    // ------------------------------------------------------------------ reader open-document page labels

    /// Record the current display page label for a reader tab's parent item key.
    pub fn set_reader_item_page_label(&mut self, item_key: &str, page_label: &str) {
        let key = item_key.trim();
        let label = page_label.trim();
        if key.is_empty() {
            return;
        }
        if label.is_empty() {
            self.reader_tab_page_labels.remove(key);
        } else {
            self.reader_tab_page_labels
                .insert(key.to_owned(), label.to_owned());
        }
    }

    /// Return the current display page label if an open reader tab matches `item_key`.
    pub fn open_reader_page_label_for_item(&self, item_key: &str) -> Option<String> {
        self.reader_tab_page_labels.get(item_key.trim()).cloned()
    }

    // ------------------------------------------------------------------ global undo / redo

    pub fn undo_label(&self) -> Option<&str> {
        self.undo_stack.undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.undo_stack.redo_label()
    }

    /// Refuse an undo or redo that would write to a read-only library. The items it changes
    /// decide, not the library on screen.
    fn guard_undo_target(
        &mut self,
        action: &crate::undo::UndoAction,
        cx: &mut Context<Self>,
    ) -> bool {
        let any_read_only = self.library_read_only
            || self.libraries.iter().any(|l| !l.editable || l.removed);
        let refused = any_read_only
            && (self.library_read_only
                || action
                    .item_keys()
                    .any(|key| self.is_library_readonly(self.owning_library(key))));
        if refused {
            let message = self.read_only_message();
            self.toast(message, None, ToastKind::Error, cx);
        }
        !refused
    }

    fn note_annotation_change(&mut self, action: &crate::undo::UndoAction) {
        if matches!(action, crate::undo::UndoAction::ReaderAnnotation { .. }) {
            self.annotations_revision = self.annotations_revision.wrapping_add(1);
        }
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.undo_stack.take_undo() else {
            return false;
        };
        if !self.guard_undo_target(&entry.action, cx) {
            self.undo_stack.restore_undo(entry);
            return false;
        }
        match crate::undo::apply_undo_action(&*self.db, &entry.action, false) {
            Ok(touched) => {
                self.note_annotation_change(&entry.action);
                let label = entry.label.clone();
                self.undo_stack.push_redo(entry);
                if !touched.is_empty() {
                    self.reindex_items(&touched);
                }
                self.services.acknowledge_db_self_write();
                self.reload_after_write(cx);
                self.toast(format!("Undid {label}"), None, ToastKind::Info, cx);
                true
            }
            Err(err) => {
                self.undo_stack.restore_undo(entry);
                self.toast("Could not undo", Some(err), ToastKind::Error, cx);
                false
            }
        }
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.undo_stack.take_redo() else {
            return false;
        };
        if !self.guard_undo_target(&entry.action, cx) {
            self.undo_stack.push_redo(entry);
            return false;
        }
        match crate::undo::apply_undo_action(&*self.db, &entry.action, true) {
            Ok(touched) => {
                self.note_annotation_change(&entry.action);
                let label = entry.label.clone();
                self.undo_stack.restore_undo(entry);
                if !touched.is_empty() {
                    self.reindex_items(&touched);
                }
                self.services.acknowledge_db_self_write();
                self.reload_after_write(cx);
                self.toast(format!("Redid {label}"), None, ToastKind::Info, cx);
                true
            }
            Err(err) => {
                self.undo_stack.push_redo(entry);
                self.toast("Could not redo", Some(err), ToastKind::Error, cx);
                false
            }
        }
    }

    pub fn record_reader_annotation_undo(
        &mut self,
        label: String,
        att_key: String,
        before: Option<Value>,
        after: Option<Value>,
        cx: &mut Context<Self>,
    ) {
        self.undo_stack.push(
            label,
            crate::undo::UndoAction::ReaderAnnotation {
                att_key,
                before,
                after,
            },
        );
        cx.notify();
    }

    pub fn push_plugin_undo(
        &mut self,
        label: String,
        plugin_id: String,
        undo_payload: String,
        redo_payload: String,
        cx: &mut Context<Self>,
    ) {
        self.undo_stack.push(
            label,
            crate::undo::UndoAction::PluginCustom {
                plugin_id,
                undo_payload,
                redo_payload,
            },
        );
        cx.notify();
    }
}

fn strip_note_html_preview(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(512));
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' => {
                in_tag = false;
                let tag = tag_buf
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    tag.as_str(),
                    "p" | "div" | "br" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote"
                ) && !out.ends_with('\n')
                {
                    out.push('\n');
                }
            }
            _ if in_tag => tag_buf.push(ch),
            _ => out.push(ch),
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

impl AppState {

    /// Warm citeproc-js up in the background for the default citation style so the first Copy
    /// Citation / Create Bibliography of the session is fast. The app calls this a few seconds
    /// after launch; from then on the poll loop calls it again whenever the default style (or
    /// engine) changes. Never blocks: the work runs on the citation worker thread. Desktop only;
    /// in the browser the page runs citeproc-js.
    pub fn prewarm_citations(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let target = if self.cite_engine == CiteEngine::Citeproc {
                self.cite_style.as_str()
            } else {
                ""
            };
            if self.cite_prewarmed_style.as_deref() == Some(target) {
                return;
            }
            if !target.is_empty() {
                self.cite_runtime.prewarm(target, None);
            }
            self.cite_prewarmed_style = Some(target.to_owned());
        }
    }

    fn cite_runtime_engine(&self) -> CiteRuntimeEngine {
        runtime_engine(self.cite_engine)
    }

    fn selected_item_plugin_context(&self) -> Option<Value> {
        self.selected_detail
            .as_ref()
            .map(|d| {
                json!({
                    "itemKey": d.data.get("key").and_then(Value::as_str).unwrap_or(""),
                    "title": d.data.get("title").and_then(Value::as_str).unwrap_or(""),
                    "itemType": d.data.get("itemType").and_then(Value::as_str).unwrap_or(""),
                    "data": d.data,
                })
            })
            .or_else(|| {
                self.primary_selected
                    .as_ref()
                    .map(|k| json!({ "itemKey": k }))
            })
    }

    pub fn sync_plugins_ui(&mut self) {
        // A plugin call may hold the host for seconds: never wait for it on the UI thread.
        let Ok(ph) = self.plugin_host.try_lock() else {
            self.plugins_ui_stale = true;
            return;
        };
        self.plugins_ui_stale = false;
        let plugins = ph
            .list_plugins()
            .into_iter()
            .map(|p| InstalledPluginInfo {
                id: p.id,
                name: p.name,
                version: p.version,
                enabled: p.enabled,
                description: p.description.unwrap_or_default(),
                permissions: p.declared_permissions.capabilities,
                aot_cached: p.aot_cached,
                pending_approval: p.pending_approval,
            })
            .collect();
        let contributions = ph.contributions();
        let mut menus = Vec::new();
        let mut columns = Vec::new();
        let mut sections = Vec::new();
        let mut reader_buttons = Vec::new();
        for c in contributions {
            let label = c.title.clone().unwrap_or_else(|| c.id.clone());
            match c.kind {
                ContributionKind::Menu | ContributionKind::Command => menus.push(PluginMenuEntry {
                    plugin_id: c.plugin_id,
                    id: c.id,
                    label,
                    icon: c.icon,
                    location: c
                        .metadata
                        .get("location")
                        .and_then(Value::as_str)
                        .unwrap_or("tools")
                        .to_owned(),
                }),
                ContributionKind::Column => columns.push(PluginColumnDef {
                    plugin_id: c.plugin_id,
                    id: c.id,
                    label,
                    width: 110.0,
                }),
                ContributionKind::ItemPaneSection => {
                    // What is on screen stays until the plugin has rendered again
                    // (`refresh_plugin_sections`).
                    let body = self
                        .plugins
                        .sections
                        .iter()
                        .find(|s| s.plugin_id == c.plugin_id && s.id == c.id)
                        .map(|s| s.body.clone())
                        .unwrap_or_else(|| {
                            c.metadata
                                .get("body")
                                .and_then(Value::as_str)
                                .unwrap_or("Plugin section ready.")
                                .to_owned()
                        });
                    sections.push(PluginSectionDef {
                        plugin_id: c.plugin_id,
                        id: c.id,
                        title: label,
                        body,
                    });
                }
                ContributionKind::ReaderButton => reader_buttons.push(PluginReaderButton {
                    plugin_id: c.plugin_id,
                    id: c.id,
                    label,
                    icon: c.icon.unwrap_or_else(|| "sparkles".into()),
                }),
                _ => {}
            }
        }
        drop(ph);
        self.plugin_sections_stale = !sections.is_empty();
        self.plugins = PluginUiRegistry {
            plugins,
            menus,
            columns,
            sections,
            reader_buttons,
        };
    }

    /// Render the plugins' item pane sections for the selected item on the background executor:
    /// one plugin call may take seconds. A request made while a render runs is carried out when
    /// that render ends.
    pub fn refresh_plugin_sections(&mut self, cx: &mut Context<Self>) {
        if self.plugin_sections_rendering {
            self.plugin_sections_stale = true;
            return;
        }
        self.plugin_sections_stale = false;
        if self.plugins.sections.is_empty() {
            return;
        }
        self.plugin_sections_rendering = true;
        let item_ctx = self.selected_item_plugin_context();
        let wanted: Vec<(String, String)> = self
            .plugins
            .sections
            .iter()
            .map(|s| (s.plugin_id.clone(), s.id.clone()))
            .collect();
        let host = Arc::clone(&self.plugin_host);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let bodies = cx
                .background_executor()
                .spawn(async move {
                    let Ok(mut ph) = host.lock() else {
                        return Vec::new();
                    };
                    wanted
                        .into_iter()
                        .filter_map(|(plugin_id, id)| {
                            let tree = ph
                                .render_ui_tree(&plugin_id, "item-pane-section", item_ctx.clone())
                                .ok()?;
                            Some((plugin_id, id, serialize_plugin_ui_tree(&tree)))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |st, cx| {
                st.plugin_sections_rendering = false;
                if st.plugin_sections_stale {
                    st.refresh_plugin_sections(cx);
                    return;
                }
                let mut changed = false;
                for (plugin_id, id, body) in bodies {
                    if let Some(sec) = st
                        .plugins
                        .sections
                        .iter_mut()
                        .find(|s| s.plugin_id == plugin_id && s.id == id)
                        && sec.body != body
                    {
                        sec.body = body;
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn run_plugin_ui_action(
        &mut self,
        plugin_id: &str,
        action_id: &str,
        payload: Value,
        cx: &mut Context<Self>,
    ) {
        let merged_payload = match payload {
            Value::Object(mut map) => {
                map.entry("surface".to_owned())
                    .or_insert_with(|| Value::String("item-pane-section".into()));
                if !map.contains_key("item") {
                    if let Some(ctx_val) = self.selected_item_plugin_context() {
                        map.insert("item".to_owned(), ctx_val);
                    }
                }
                Value::Object(map)
            }
            Value::Null => json!({
                "surface": "item-pane-section",
                "item": self.selected_item_plugin_context(),
            }),
            other => json!({
                "surface": "item-pane-section",
                "value": other,
                "item": self.selected_item_plugin_context(),
            }),
        };

        let ui_action = PluginUiAction {
            plugin_id: plugin_id.to_owned(),
            control_id: action_id.to_owned(),
            payload: merged_payload,
        };

        let action_res = self
            .plugin_host
            .lock()
            .map_err(|_| "plugin host lock poisoned".to_owned())
            .and_then(|mut ph| ph.invoke_ui_action(ui_action));
        match action_res {
            Ok(tree) => {
                let serialized = serialize_plugin_ui_tree(&tree);
                let mut updated = false;
                for sec in &mut self.plugins.sections {
                    if sec.plugin_id == plugin_id {
                        sec.body = serialized.clone();
                        updated = true;
                    }
                }
                if !updated {
                    self.plugins.sections.push(PluginSectionDef {
                        plugin_id: plugin_id.to_owned(),
                        id: tree.surface.clone(),
                        title: tree.title.clone(),
                        body: serialized,
                    });
                }
                self.toast(
                    format!("Plugin action: {action_id}"),
                    Some(format!("Updated {}", tree.title)),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(err) => {
                self.toast(
                    format!("Plugin action failed: {action_id}"),
                    Some(err),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    /// Refresh `self.service_status` from live `ServicesManager` handles (returns `true` if changed).
    pub fn refresh_service_status(&mut self) -> bool {
        let svc_st = self.services.status();
        let live_translator_count = self.translators.count();
        let next = ServiceStatus {
            connector_running: svc_st.running,
            connector_port: svc_st.port.unwrap_or(0),
            api_port: svc_st.api_port.unwrap_or(0),
            zotero_port_state: svc_st.zotero_port_state,
            word_processor_running: svc_st.word_processor_running,
            word_processor_port: svc_st.word_processor_port.unwrap_or(0),
            word_processor_port_state: svc_st.word_processor_port_state,
            zotero_compat: svc_st.compat_settings,
            mcp_enabled: svc_st.running,
            translator_count: live_translator_count,
            citeproc_ready: self.service_status.citeproc_ready,
            wasmtime_ready: self.service_status.wasmtime_ready,
            zotero_username: self.service_status.zotero_username.clone(),
            webdav_url: self.service_status.webdav_url.clone(),
        };
        if next != self.service_status {
            let translators_changed = next.translator_count != self.service_status.translator_count;
            self.service_status = next;
            if translators_changed {
                self.sync_translator_status_bridge();
            }
            true
        } else {
            false
        }
    }

    /// Current persisted/active Zotero port compatibility & background service settings.
    pub fn zotero_compat_settings(&self) -> zn_services::ZoteroCompatSettings {
        self.service_status.zotero_compat.clone()
    }

    /// Update Zotero port compatibility & background service settings live, persist them to disk,
    /// and sync OS start-at-login registration.
    pub fn set_zotero_compat_settings(
        &mut self,
        settings: zn_services::ZoteroCompatSettings,
        cx: &mut Context<Self>,
    ) {
        self.services.apply_zotero_compat_settings(settings.clone());
        if let Err(err) = zn_services::save_zotero_compat_settings(&settings) {
            self.toast(
                "Could not save Zotero port settings",
                Some(err.to_string()),
                ToastKind::Error,
                cx,
            );
        }
        if let Err(err) =
            zn_services::apply_start_at_login(settings.start_at_login, settings.background_mode)
        {
            self.toast(
                "Could not update start-at-login setting",
                Some(err.to_string()),
                ToastKind::Error,
                cx,
            );
        }
        let _ = self.refresh_service_status();
        if !settings.prompt_missing_connectors {
            self.connector_setup_notice = None;
        }
        cx.notify();
    }

    /// Toggle whether Zinc notifies at startup if the Word add-in or Browser connector is missing.
    pub fn set_prompt_missing_connectors(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let mut settings = self.zotero_compat_settings();
        if settings.prompt_missing_connectors == enabled {
            return;
        }
        settings.prompt_missing_connectors = enabled;
        self.set_zotero_compat_settings(settings, cx);
    }

    /// Dismiss the startup connector reminder for this session, or permanently ("Never ask again").
    pub fn dismiss_connector_setup_notice(
        &mut self,
        never_ask_again: bool,
        cx: &mut Context<Self>,
    ) {
        self.connector_setup_notice = None;
        if never_ask_again {
            self.set_prompt_missing_connectors(false, cx);
        } else {
            cx.notify();
        }
    }

    /// Prevent the automatic startup connector reminder from firing (e.g. standalone `--focus-dialog`).
    pub fn suppress_startup_connector_prompt(&mut self) {
        self.connector_probe_started = true;
        self.connector_setup_notice = None;
    }

    /// Probe Word add-in & Browser connector installation status on a background thread.
    /// When `check_startup_notice` is `true`, populates `connector_setup_notice` if any applicable
    /// connector is missing and `prompt_missing_connectors` is enabled.
    pub fn refresh_integrations_status(
        &mut self,
        check_startup_notice: bool,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = check_startup_notice;
            self.integrations_status = zn_services::integrations_status();
            self.integrations_loaded = true;
            cx.notify();
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let probed = cx
                    .background_executor()
                    .spawn(async move { zn_services::integrations_status() })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.integrations_status = probed;
                    st.integrations_loaded = true;
                    let missing =
                        zn_services::detect_missing_connectors_for_host(&st.integrations_status);
                    if check_startup_notice {
                        if st.zotero_compat_settings().prompt_missing_connectors
                            && !matches!(st.open_dialog, Some(ActiveDialog::FirstRun))
                        {
                            st.connector_setup_notice = missing;
                        }
                    } else if st.connector_setup_notice.is_some() {
                        // Keep an already-visible notice in sync (or clear it once installed).
                        st.connector_setup_notice = missing;
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Install (or reinstall) or uninstall the Microsoft Word COM add-in on a background thread.
    pub fn run_word_addin_action(&mut self, install: bool, cx: &mut Context<Self>) {
        if self.integrations_busy.is_some() {
            return;
        }
        self.integrations_busy = Some("word".to_owned());
        cx.notify();

        #[cfg(target_arch = "wasm32")]
        {
            self.integrations_busy = None;
            let _ = install;
            self.toast(
                "Desktop only",
                Some("Installing the Microsoft Word add-in requires the desktop app.".to_owned()),
                ToastKind::Info,
                cx,
            );
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        if install {
                            zn_services::install_word_addin()
                        } else {
                            zn_services::uninstall_word_addin()
                        }
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.integrations_busy = None;
                    match res {
                        Ok(updated) => {
                            st.integrations_status = updated;
                            st.integrations_loaded = true;
                            if st.connector_setup_notice.is_some() {
                                st.connector_setup_notice =
                                    zn_services::detect_missing_connectors_for_host(
                                        &st.integrations_status,
                                    );
                            }
                            let (title, desc) = if install {
                                (
                                    "Microsoft Word add-in installed",
                                    "Open Word and look for the Zinc tab on the ribbon.",
                                )
                            } else {
                                (
                                    "Microsoft Word add-in uninstalled",
                                    "Removed from Microsoft Word. Your library and documents were not touched.",
                                )
                            };
                            st.toast(title, Some(desc.to_owned()), ToastKind::Success, cx);
                        }
                        Err(err) => {
                            let title = if install {
                                "Could not install Word add-in"
                            } else {
                                "Could not uninstall Word add-in"
                            };
                            st.toast(title, Some(err), ToastKind::Error, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Install (or reinstall) or uninstall the Browser Connector native messaging host in background.
    pub fn run_browser_connector_action(&mut self, install: bool, cx: &mut Context<Self>) {
        if self.integrations_busy.is_some() {
            return;
        }
        self.integrations_busy = Some("chrome".to_owned());
        cx.notify();

        #[cfg(target_arch = "wasm32")]
        {
            self.integrations_busy = None;
            let _ = install;
            self.toast(
                "Desktop only",
                Some("Installing the Browser Connector host requires the desktop app.".to_owned()),
                ToastKind::Info,
                cx,
            );
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        if install {
                            zn_services::install_browser_connector()
                        } else {
                            zn_services::uninstall_browser_connector()
                        }
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.integrations_busy = None;
                    match res {
                        Ok(updated) => {
                            st.integrations_status = updated;
                            st.integrations_loaded = true;
                            if st.connector_setup_notice.is_some() {
                                st.connector_setup_notice =
                                    zn_services::detect_missing_connectors_for_host(
                                        &st.integrations_status,
                                    );
                            }
                            let (title, desc) = if install {
                                (
                                    "Browser Connector host installed",
                                    "Registered native messaging host for Chrome and Edge.",
                                )
                            } else {
                                (
                                    "Browser Connector host uninstalled",
                                    "Removed native messaging host registration.",
                                )
                            };
                            st.toast(title, Some(desc.to_owned()), ToastKind::Success, cx);
                        }
                        Err(err) => {
                            let title = if install {
                                "Could not install Browser Connector"
                            } else {
                                "Could not uninstall Browser Connector"
                            };
                            st.toast(title, Some(err), ToastKind::Error, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Seed an active integration dialog discovered from a running headless `--serve` daemon
    /// (used by standalone `--focus-dialog` windows so answering routes back to that daemon).
    pub fn set_remote_integration_dialog(
        &mut self,
        dlg: zn_services::PendingIntegrationDialog,
        cx: &mut Context<Self>,
    ) {
        self.remote_daemon_dialog_id = Some(dlg.id.clone());
        self.open_dialog = Some(ActiveDialog::IntegrationDialog(dlg));
        cx.notify();
    }

    /// Answer (or cancel with `None`) a pending interactive Word / LibreOffice / WordCraft dialog.
    pub fn answer_integration_dialog(
        &mut self,
        id: &str,
        secret: &str,
        result: Option<Value>,
        cx: &mut Context<Self>,
    ) {
        if id.starts_with(UNIVERSAL_CITE_DIALOG_PREFIX) {
            if matches!(
                &self.open_dialog,
                Some(ActiveDialog::IntegrationDialog(d)) if d.id == id
            ) {
                self.open_dialog = None;
            }
            cx.notify();
            return;
        }
        let answer_res = if self.remote_daemon_dialog_id.as_deref() == Some(id) {
            self.remote_daemon_dialog_id = None;
            zn_services::answer_remote_daemon_dialog(
                zn_services::configured_api_port(),
                id,
                secret,
                result,
            )
        } else {
            self.services.answer_integration_dialog(id, secret, result)
        };
        if let Err(err) = answer_res {
            self.toast(
                "Word processor dialog failed",
                Some(err),
                ToastKind::Error,
                cx,
            );
        }
        if matches!(
            &self.open_dialog,
            Some(ActiveDialog::IntegrationDialog(d)) if d.id == id
        ) {
            self.open_dialog = None;
        }
        cx.notify();
    }

    /// Stop all background HTTP / Word Processor servers (used before handing off to `--serve`).
    pub fn stop_services(&mut self) {
        self.services.stop_connector();
        self.services.stop_watched_folders();
        let _ = self.refresh_service_status();
    }

    /// Consume the pending window-activate request raised by an incoming word-processor dialog.
    pub fn take_pending_window_activate(&mut self) -> bool {
        std::mem::take(&mut self.pending_window_activate)
    }

    /// Ask the item list to render the page-1 card thumbnail of a newly added PDF attachment.
    /// Keeps at most [`MAX_PENDING_THUMB_PREWARMS`] keys; a repeated key is ignored.
    pub fn queue_pdf_thumb_prewarm(&mut self, att_key: impl Into<String>) {
        let att_key = att_key.into();
        if att_key.is_empty()
            || self.pending_thumb_prewarms.len() >= MAX_PENDING_THUMB_PREWARMS
            || self.pending_thumb_prewarms.contains(&att_key)
        {
            return;
        }
        self.pending_thumb_prewarms.push(att_key);
    }

    pub fn has_pending_thumb_prewarms(&self) -> bool {
        !self.pending_thumb_prewarms.is_empty()
    }

    pub fn take_pending_thumb_prewarms(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_thumb_prewarms)
    }

    pub fn poll_services(&mut self, cx: &mut Context<Self>) {
        self.poll_service_events(cx);
    }

    /// Polls any `--serve` daemon holding the preferred API port for pending word-processor
    /// dialogs, and attempts to reclaim the preferred API port once free — strictly off the UI
    /// thread with an in-flight guard and exponential backoff so synchronous HTTP / TCP bind
    /// retries never freeze painting or scrolling.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_remote_daemon_and_rebind_async(&mut self, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        if let Some(next_at) = self.remote_daemon_next_poll_at
            && now < next_at
        {
            return;
        }
        if self
            .remote_daemon_poll_in_flight
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }

        let preferred_port = zn_services::configured_api_port();
        let rebind_req = self.services.prepare_api_port_rebind();
        let in_flight = Arc::clone(&self.remote_daemon_poll_in_flight);

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let _in_flight_guard = AtomicBoolResetGuard(in_flight);
            let (remote_dlg, rebound) = cx
                .background_executor()
                .spawn(async move {
                    let remote_dlg = zn_services::poll_remote_daemon_dialog(preferred_port);
                    let rebound = if remote_dlg.is_none() {
                        rebind_req.and_then(zn_services::ApiRebindRequest::try_bind)
                    } else {
                        None
                    };
                    (remote_dlg, rebound)
                })
                .await;

            let mut handle_to_stop = None;
            let _ = this.update(cx, |st, cx| {
                let is_local_universal_picker = matches!(
                    &st.open_dialog,
                    Some(ActiveDialog::IntegrationDialog(d)) if d.kind == UNIVERSAL_CITE_DIALOG_KIND
                );
                let mut should_notify = false;
                if let Some(remote_dlg) = remote_dlg {
                    st.remote_daemon_backoff_ms = 0;
                    st.remote_daemon_next_poll_at = None;
                    if !is_local_universal_picker {
                        let already_showing = matches!(
                            &st.open_dialog,
                            Some(ActiveDialog::IntegrationDialog(cur)) if cur.id == remote_dlg.id
                        );
                        st.remote_daemon_dialog_id = Some(remote_dlg.id.clone());
                        if !already_showing {
                            st.open_dialog = Some(ActiveDialog::IntegrationDialog(remote_dlg));
                            st.pending_window_activate = true;
                            should_notify = true;
                        }
                    }
                    if let Some(unused_handle) = rebound {
                        handle_to_stop = Some(unused_handle);
                    }
                } else {
                    if !is_local_universal_picker
                        && st.remote_daemon_dialog_id.is_some()
                        && matches!(st.open_dialog, Some(ActiveDialog::IntegrationDialog(_)))
                    {
                        st.open_dialog = None;
                        st.remote_daemon_dialog_id = None;
                        should_notify = true;
                    }
                    if let Some(new_handle) = rebound {
                        handle_to_stop = st.services.install_rebound_api_server(new_handle);
                        st.remote_daemon_backoff_ms = 0;
                        st.remote_daemon_next_poll_at = None;
                        if st.refresh_service_status() {
                            should_notify = true;
                        }
                    } else {
                        let next_ms = if st.remote_daemon_backoff_ms == 0 {
                            1_000
                        } else {
                            (st.remote_daemon_backoff_ms * 2).min(15_000)
                        };
                        st.remote_daemon_backoff_ms = next_ms;
                        st.remote_daemon_next_poll_at =
                            Some(std::time::Instant::now() + Duration::from_millis(next_ms));
                    }
                }
                if should_notify {
                    cx.notify();
                }
            });

            if let Some(mut old_handle) = handle_to_stop {
                cx.background_executor()
                    .spawn(async move {
                        old_handle.stop();
                    })
                    .detach();
            }
        })
        .detach();
    }

    pub fn poll_service_events(&mut self, cx: &mut Context<Self>) {
        // Signing out or shutting down ends the process without dropping anything. Every quit
        // handler runs before any handler's future, so this flush sees their last writes too.
        #[cfg(not(target_arch = "wasm32"))]
        if self.quit_flush.is_none() {
            self.quit_flush = Some(cx.on_app_quit(|_, _| async { bg_persist::flush() }));
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.apply_plugin_ui_actions(cx);
        // Better BibTeX: citation keys, selection hints and automatic exports.
        self.bbt_tick(cx);
        let mut should_notify = false;

        // 0. Pick up deferred background services & plugins first so step 1c immediately
        // observes incoming word-processor dialogs and live port status on the real handle.
        #[cfg(not(target_arch = "wasm32"))]
        if self.drain_bg_services() {
            should_notify = true;
        }

        // 1. Drain HTTP Connector / MCP / Word reveal events. Connector saves pre-warm favicons
        // only while the card setting allows site icon fetches.
        zn_services::favicon_cache::set_prewarm_enabled(self.card_fetch_site_icons);
        let events = self.services.drain_events();
        for ev in events {
            match ev {
                ServiceEvent::ProxyDetected { scheme, host } => {
                    self.add_detected_proxy(scheme, host, cx);
                }
                ServiceEvent::ItemsSaved {
                    keys,
                    titles,
                    raw_items,
                } => {
                    // For in-memory demo mode, mirror saved items directly into the open DB
                    if self.is_demo && !raw_items.is_empty() {
                        for item in raw_items {
                            if let Value::Object(mut map) = item {
                                map.entry("itemType".to_owned())
                                    .or_insert_with(|| Value::String("webpage".into()));
                                let _ = create_item(
                                    &*self.db,
                                    &map,
                                    Some(self.library_id),
                                    CreateItemOptions::default(),
                                );
                            }
                        }
                    }
                    self.services.acknowledge_db_self_write();
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        self.bbt.invalidate_caches();
                        self.live_bib.invalidate_bidirectional_cache();
                    }
                    if self.fast_boot {
                        self.reload_all_async(cx);
                        #[cfg(not(target_arch = "wasm32"))]
                        if !keys.is_empty()
                            && !self.is_demo
                            && !self.db_path.trim().is_empty()
                            && self.db_path != ":memory:"
                        {
                            let db_path = self.db_path.clone();
                            let keys_bg = keys.clone();
                            let db_guard = self.services.begin_db_self_write();
                            cx.background_executor()
                                .spawn(async move {
                                    let _db_guard = db_guard;
                                    if let Ok(db) = RusqliteBackend::open_existing(&db_path) {
                                        let key_refs: Vec<&str> =
                                            keys_bg.iter().map(String::as_str).collect();
                                        let _ = zn_search::search::fts::index_items(&db, &key_refs);
                                        drop(db);
                                    }
                                })
                                .detach();
                        } else {
                            self.reindex_items(&keys);
                        }
                        #[cfg(target_arch = "wasm32")]
                        self.reindex_items(&keys);
                    } else {
                        self.reload_all_sync();
                        self.load_selected_detail_sync();
                        self.reindex_items(&keys);
                    }
                    let label = titles
                        .first()
                        .cloned()
                        .unwrap_or_else(|| format!("{} item(s)", keys.len()));
                    self.toast(
                        "Saved from Browser Connector",
                        Some(label),
                        ToastKind::Success,
                        cx,
                    );
                }
                ServiceEvent::PdfThumbPrewarm { att_keys } => {
                    for att_key in att_keys {
                        self.queue_pdf_thumb_prewarm(att_key);
                    }
                    should_notify = true;
                }
                ServiceEvent::Reveal(req) => {
                    self.pending_reveal_activate = true;
                    if self.reveal_item_when_loaded(&req.item_key, req.open_attachment, cx) {
                        self.toast("Revealed item", Some(req.item_key), ToastKind::Info, cx);
                    }
                    should_notify = true;
                }
            }
        }

        // Plugin work that had to wait: the host was running a plugin, or there was no window yet.
        if self.plugins_ui_stale {
            self.sync_plugins_ui();
            should_notify |= !self.plugins_ui_stale;
        }
        if self.plugin_sections_stale {
            self.refresh_plugin_sections(cx);
        }

        // 1b. Pick up what syncing with Zotero on this computer has done (before the file watcher
        // below, so the library writes of that background thread are not reported as outside changes).
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_zotero_local_sync(cx);

        // 1b2. Drain settled watched-folder files and import/auto-match them off the UI thread.
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_watched_folders(cx);

        // 1c. Live port status updates (e.g. when Zotero closes and Zinc acquires :23119 / :23116)
        // and incoming interactive word-processor dialogs (LibreOffice / WordCraft / Word).
        if self.refresh_service_status() {
            should_notify = true;
        }
        // 1d. One-time startup probe for Word add-in & Browser connector installation status.
        if !self.connector_probe_started
            && !self.is_demo
            && cfg!(not(test))
            && std::env::var_os("ZN_AUTOMATION").is_none()
            && !matches!(self.open_dialog, Some(ActiveDialog::FirstRun))
        {
            self.connector_probe_started = true;
            self.refresh_integrations_status(true, cx);
        }
        if self.services.take_open_cite_picker_requested() {
            self.open_universal_cite_picker(cx);
            should_notify = true;
        }
        if self.services.take_show_window_requested() {
            self.pending_reveal_activate = true;
            should_notify = true;
        }
        if self.services.take_translator_sync_requested() {
            if !self.translator_sync_busy {
                self.sync_optional_zotero_translators(cx);
            }
            should_notify = true;
        }
        if self.services.take_sparse_webpage_saved() {
            self.handle_sparse_webpage_saved(cx);
            should_notify = true;
        }
        let is_local_universal_picker = matches!(
            &self.open_dialog,
            Some(ActiveDialog::IntegrationDialog(d)) if d.kind == UNIVERSAL_CITE_DIALOG_KIND
        );
        if let Some(pending_dlg) = self.services.poll_pending_integration_dialog() {
            self.remote_daemon_dialog_id = None;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.remote_daemon_backoff_ms = 0;
                self.remote_daemon_next_poll_at = None;
            }
            let already_showing = matches!(
                &self.open_dialog,
                Some(ActiveDialog::IntegrationDialog(cur)) if cur.id == pending_dlg.id
            );
            if !already_showing {
                self.open_dialog = Some(ActiveDialog::IntegrationDialog(pending_dlg));
                self.pending_window_activate = true;
                should_notify = true;
            }
        } else if !is_local_universal_picker
            && !self.is_demo
            && cfg!(not(test))
            && std::env::var_os("ZN_AUTOMATION").is_none()
            && self.service_status.api_port != 0
            && self.service_status.api_port != zn_services::configured_api_port()
        {
            #[cfg(not(target_arch = "wasm32"))]
            self.poll_remote_daemon_and_rebind_async(cx);
        } else if !is_local_universal_picker
            && matches!(self.open_dialog, Some(ActiveDialog::IntegrationDialog(_)))
        {
            // The local dialog was answered or cancelled externally (e.g. via HTTP or timeout).
            self.open_dialog = None;
            self.remote_daemon_dialog_id = None;
            should_notify = true;
        }

        // 1b3. Standalone `.bib` live two-way sync and bidirectional linked `.bib` auto-exports
        // (throttled to ~1 s; zero work when neither is active).
        #[cfg(not(target_arch = "wasm32"))]
        if self.poll_live_bib_if_due(cx) {
            should_notify = true;
        }

        // 1b4. Watched `.docx` / `.odt` / `.rtf` / `.md` manuscripts auto-formatted on save
        // (throttled to ~1 s; O(1) zero syscalls when no documents are watched).
        #[cfg(not(target_arch = "wasm32"))]
        if self.poll_watched_documents_if_due(cx) {
            should_notify = true;
        }

        // 2. Check outside-DB-change file watcher.
        if !self.is_standalone_bib() && self.services.external_db_changed() {
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.bbt.invalidate_caches();
                self.live_bib.invalidate_bidirectional_cache();
                self.queue_missing_file_index(cx);
            }
            self.reload_all_async(cx);
            self.toast("Library updated externally", None, ToastKind::Info, cx);
        }

        // 3. Sync interactive conflict queue.
        let conflicts = self.services.sync_conflicts();
        if conflicts != self.sync_conflicts {
            self.sync_conflicts = conflicts;
            should_notify = true;
        }

        // 4. Sync Find-Full-Text batch job progress.
        let next_ft = self.services.fulltext_progress();
        if next_ft != self.fulltext_progress {
            let just_finished =
                self.fulltext_progress.active && !next_ft.active && next_ft.total > 0;
            let found = next_ft.found;
            let total = next_ft.total;
            self.fulltext_progress = next_ft;
            if just_finished {
                self.toast(
                    format!("Full-text lookup finished ({found}/{total} found)"),
                    None,
                    if found > 0 {
                        ToastKind::Success
                    } else {
                        ToastKind::Info
                    },
                    cx,
                );
            } else {
                should_notify = true;
            }
        }

        // 5. Check pending Zotero OAuth loopback callback.
        if self.check_oauth_callback(cx) {
            should_notify = false; // toast already notified
        }

        // 6. Sync background translator discovery count once indexing finishes.
        let next_translator_count = self.translators.count();
        if next_translator_count != self.service_status.translator_count {
            self.service_status.translator_count = next_translator_count;
            trace_mark(
                "bg_translators_ready",
                &format!("count={next_translator_count}"),
            );
            should_notify = true;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            // 8. Pick up deferred background hydration (full 500-item page & group buckets).
            if self.drain_bg_hydration() {
                should_notify = true;
            }
            // 8b. A reveal that arrived before its item was loaded.
            if self.pending_reveal_after_load.is_some() && self.replay_pending_reveal(cx) {
                should_notify = true;
            }

            // 9. Pick up on-demand tags load (triggered only when the user opens Tags).
            if self.drain_bg_tags() {
                should_notify = true;
            }

            // 10. Documents (Word, LibreOffice, Google Docs) follow the engine setting.
            self.cite_runtime
                .set_document_engine(runtime_engine(self.cite_engine));
            self.cite_runtime
                .set_include_paper_urls(self.cite_paper_article_urls);

            // 11. Re-warm citations when the default style changes (after the launch warm-up).
            if self.cite_prewarmed_style.is_some() {
                self.prewarm_citations();
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.spawn_wasm_hydration_if_needed(cx);
        }

        if should_notify {
            cx.notify();
        }
    }

    pub fn check_oauth_callback(&mut self, cx: &mut Context<Self>) -> bool {
        let payload = self
            .oauth_listener
            .as_ref()
            .and_then(OAuthCallbackHandle::poll_result);
        let Some(payload) = payload else {
            return false;
        };
        if let Some(mut handle) = self.oauth_listener.take() {
            handle.stop();
        }
        self.oauth_callback_url = None;
        let preview: String = payload.oauth_token.chars().take(12).collect();
        self.oauth_last_payload = Some(payload);
        if self.service_status.zotero_username.is_none() {
            self.service_status.zotero_username = Some("Zotero OAuth".into());
        }
        self.sync_status = SyncState::Synced("Authorized via OAuth".into());
        self.toast(
            "Zotero browser authorization received",
            Some(format!(
                "Callback token {preview}… captured. You may also paste a personal API key directly."
            )),
            ToastKind::Success,
            cx,
        );
        true
    }

    pub fn start_zotero_oauth(&mut self, cx: &mut Context<Self>) {
        if let Some(mut prev) = self.oauth_listener.take() {
            prev.stop();
        }
        match zn_services::start_local_oauth_callback_listener() {
            Ok(handle) => {
                let port = handle.port();
                let callback_url = handle.callback_url().to_owned();
                let req_token = std::env::var("ZOTERO_OAUTH_REQUEST_TOKEN")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "zinc-desktop".to_owned());
                let auth_url = zn_services::build_zotero_authorize_url(&req_token, port);
                self.oauth_callback_url = Some(callback_url.clone());
                self.oauth_listener = Some(handle);

                // Spawn background poll waiting for the loopback callback (up to 5 minutes).
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    for _ in 0..1200 {
                        cx.background_executor()
                            .timer(Duration::from_millis(250))
                            .await;
                        let done = this
                            .update(cx, |st, cx| {
                                zn_ui_theme::hot_call(|| {
                                    st.check_oauth_callback(cx) || st.oauth_listener.is_none()
                                })
                            })
                            .unwrap_or(true);
                        if done {
                            break;
                        }
                    }
                })
                .detach();

                match zn_ui_theme::platform::open_external_url_in_app(&auth_url, cx) {
                    Ok(()) => {
                        self.toast(
                            "Opened Zotero authorization in browser",
                            Some(format!(
                                "Listening on {callback_url} — approve in browser or paste your Zotero API key below."
                            )),
                            ToastKind::Info,
                            cx,
                        );
                    }
                    Err(e) => {
                        self.toast(
                            "Could not open system browser",
                            Some(format!("{e} (you can paste a Zotero API key directly)")),
                            ToastKind::Error,
                            cx,
                        );
                    }
                }
            }
            Err(err) => {
                self.toast(
                    "Could not start local OAuth listener",
                    Some(err),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    pub fn push_sync_conflict(&mut self, conflict: SyncConflict, cx: &mut Context<Self>) {
        self.services.push_sync_conflict(conflict);
        self.sync_conflicts = self.services.sync_conflicts();
        cx.notify();
    }

    pub fn resolve_sync_conflict(
        &mut self,
        conflict_id: &str,
        resolution: ConflictResolution,
        cx: &mut Context<Self>,
    ) {
        match self
            .services
            .resolve_sync_conflict(conflict_id, resolution, Some(&*self.db), None)
        {
            Ok(outcome) => {
                self.services.acknowledge_db_self_write();
                self.sync_conflicts = self.services.sync_conflicts();
                self.reload_all_sync();
                self.load_selected_detail_sync();
                if self.sync_conflicts.is_empty() {
                    self.sync_status = SyncState::Synced(outcome.message.clone());
                }
                self.toast(
                    "Sync conflict resolved",
                    Some(outcome.message),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(err) => {
                self.sync_conflicts = self.services.sync_conflicts();
                self.toast(
                    "Could not resolve sync conflict",
                    Some(err),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    pub fn start_fulltext_batch(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        let mut entries: Vec<(String, String, Option<String>, Option<String>)> =
            Vec::with_capacity(keys.len());
        for key in keys {
            if let Ok(Some(det)) = get_item_detail(&*self.db, &key) {
                let title = det
                    .data
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Untitled")
                    .to_owned();
                let doi = det
                    .data
                    .get("DOI")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let url = det
                    .data
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                entries.push((key, title, doi, url));
            }
        }
        let count = entries.len();
        if count == 0 {
            self.toast(
                "No items queued for full-text lookup",
                None,
                ToastKind::Info,
                cx,
            );
            return;
        }
        self.services.start_fulltext_batch_configured(entries, self.fulltext_settings.clone());
        self.fulltext_progress = self.services.fulltext_progress();
        self.toast(
            format!("Finding full text for {count} item(s)…"),
            None,
            ToastKind::Info,
            cx,
        );
    }

    pub fn open_popup_menu(
        &mut self,
        position: Point<Pixels>,
        width: f32,
        items: Vec<PopupMenuItem>,
        cx: &mut Context<Self>,
    ) {
        self.open_menu = Some(OpenMenu {
            position,
            width,
            items,
            highlight: None,
            submenus: Vec::new(),
        });
        cx.notify();
    }

    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.open_menu.take().is_some() {
            cx.notify();
        }
    }

    fn stored_creators(&self, key: &str) -> Vec<Value> {
        get_item_detail(&*self.db, key)
            .ok()
            .flatten()
            .and_then(|d| d.data.get("creators").and_then(Value::as_array).cloned())
            .unwrap_or_default()
    }

    /// Change the creator type of the creator at `index` (the item pane's creator-type menu).
    pub fn set_creator_type(
        &mut self,
        key: &str,
        index: usize,
        creator_type: &str,
        cx: &mut Context<Self>,
    ) {
        let mut creators = self.stored_creators(key);
        let Some(obj) = creators.get_mut(index).and_then(Value::as_object_mut) else {
            return;
        };
        obj.insert(
            "creatorType".to_owned(),
            Value::String(creator_type.to_owned()),
        );
        self.patch_item_field(key, "creators", Value::Array(creators), cx);
    }

    /// Move the creator at `index` to position `target` (Move up / Move down / Move to top).
    pub fn move_creator(&mut self, key: &str, index: usize, target: usize, cx: &mut Context<Self>) {
        let mut creators = self.stored_creators(key);
        if index >= creators.len() || target >= creators.len() || index == target {
            return;
        }
        let moved = creators.remove(index);
        creators.insert(target, moved);
        self.patch_item_field(key, "creators", Value::Array(creators), cx);
    }

    pub fn run_menu_action(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        let previous_menu = self.open_menu.take();
        match action {
            MenuAction::SetQuickSearchMode(m) => self.set_qmode(m, cx),
            MenuAction::SetViewMode(m) => self.set_view_mode(m, cx),
            MenuAction::SetGroupBy(g) => self.set_group_by(g, cx),
            MenuAction::SetSortLevel { index, key, dir } => {
                if index < self.sort_levels.len() {
                    self.sort_levels[index] = SortLevel { key, dir };
                } else {
                    self.sort_levels.push(SortLevel { key, dir });
                }
                self.reload_items_async_or_sync(cx);
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::AddSortLevel { key } => {
                if self.sort_levels.len() < 4 && !self.sort_levels.iter().any(|l| l.key == key) {
                    let dir = SortLevel::default_dir_for(&key);
                    self.sort_levels.push(SortLevel { key, dir });
                    self.reload_items_async_or_sync(cx);
                    self.save_prefs_now();
                    cx.notify();
                }
            }
            MenuAction::RemoveSortLevel { index } => {
                if self.sort_levels.len() > 1 && index < self.sort_levels.len() {
                    self.sort_levels.remove(index);
                    self.reload_items_async_or_sync(cx);
                    self.save_prefs_now();
                    cx.notify();
                }
            }
            MenuAction::ToggleColumn(col) => {
                if col != "title" {
                    if let Some(pos) = self.visible_columns.iter().position(|c| c == &col) {
                        self.visible_columns.remove(pos);
                    } else {
                        self.visible_columns.push(col);
                    }
                    self.save_prefs_now();
                    cx.notify();
                }
            }
            MenuAction::RestoreColumnOrder => {
                self.visible_columns = default_visible_columns();
                self.column_widths = default_column_widths();
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::AutofitColumn(col) => {
                self.pending_table_column_action = Some(TableColumnAction::AutofitColumn(col));
                cx.notify();
            }
            MenuAction::AutofitAllColumns => {
                self.pending_table_column_action = Some(TableColumnAction::AutofitAllColumns);
                cx.notify();
            }
            MenuAction::FitColumnsToWindow => {
                self.pending_table_column_action = Some(TableColumnAction::FitColumnsToWindow);
                cx.notify();
            }
            MenuAction::OpenNewItemDialog(ty) => {
                if !self.guard_writable(cx) {
                    return;
                }
                self.open_dialog = Some(ActiveDialog::NewItem { item_type: ty });
                cx.notify();
            }
            MenuAction::OpenAddByIdentifierDialog => {
                if !self.guard_writable(cx) {
                    return;
                }
                self.open_dialog = Some(ActiveDialog::AddByIdentifier);
                cx.notify();
            }
            MenuAction::OpenNewCollectionDialog(parent) => {
                if !self.guard_writable(cx) {
                    return;
                }
                self.open_dialog = Some(ActiveDialog::NewCollection {
                    parent_key: parent,
                    initial: String::new(),
                });
                cx.notify();
            }
            MenuAction::OpenRenameCollectionDialog { key, current } => {
                self.open_dialog = Some(ActiveDialog::RenameCollection { key, current });
                cx.notify();
            }
            MenuAction::ConfirmDeleteCollection { key, name } => {
                self.open_dialog = Some(ActiveDialog::ConfirmDeleteCollection { key, name });
                cx.notify();
            }
            MenuAction::ConfirmEmptyTrash => {
                let trash_opts = ListOptions {
                    library: Some(self.library_id),
                    trash: true,
                    limit: Some(1),
                    ..Default::default()
                };
                let count = list_items(&*self.db, &trash_opts)
                    .map(|l| l.total)
                    .unwrap_or(0);
                if count == 0 {
                    self.toast("The Trash is empty", None, ToastKind::Info, cx);
                } else {
                    self.open_dialog = Some(ActiveDialog::ConfirmEmptyTrash { count });
                    cx.notify();
                }
            }
            MenuAction::ToggleShowAutoTags => {
                self.show_auto_tags = !self.show_auto_tags;
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::ClearTagFilter => {
                self.clear_tag_filter(cx);
            }
            MenuAction::OpenTagColorPicker(tag) => {
                self.open_dialog = Some(ActiveDialog::TagColorPicker { tag });
                cx.notify();
            }
            MenuAction::ConfirmDeleteTag(tag) => {
                self.open_dialog = Some(ActiveDialog::ConfirmDeleteTag { tag });
                cx.notify();
            }
            MenuAction::CopyCitation(k) => self.copy_citation(&k, false, cx),
            MenuAction::CopyBibliography(k) => self.copy_citation(&k, true, cx),
            MenuAction::CopyDoi(doi) => {
                cx.write_to_clipboard(ClipboardItem::new_string(doi.clone()));
                self.toast("Copied DOI", Some(doi), ToastKind::Success, cx);
            }
            MenuAction::ToggleStar(k) => self.toggle_star(&k, cx),
            MenuAction::MoveItemsToTrash(keys) => self.confirm_move_to_trash(keys, cx),
            MenuAction::ConfirmDeletePermanently(keys) => self.confirm_delete_permanently(&keys, cx),
            MenuAction::ConfirmRemoveItemsFromCollection {
                collection_key,
                keys,
            } => self.confirm_remove_items_from_collection(&collection_key, &keys, cx),
            MenuAction::ConfirmDeleteAutomaticTags => self.confirm_delete_automatic_tags(cx),
            MenuAction::RestoreItems(keys) => self.set_items_deleted(&keys, false, cx),
            MenuAction::OpenItemPrimary(k) => {
                if let Some(item) = self.items.iter().find(|i| i.key == k).cloned() {
                    if let Some(att) = item.primary_attachment {
                        self.open_attachment_tab(&att.key, &item.title, &item.key, cx);
                    }
                }
            }
            MenuAction::OpenSettingsSection(sec) => self.open_settings(Some(&sec), cx),
            MenuAction::SetThemeMode(m) => {
                self.theme_mode = m;
                self.apply_theme(cx);
            }
            MenuAction::ToggleLeftSidebar => {
                self.left_open = !self.left_open;
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::ToggleRightPane => {
                self.right_open = !self.right_open;
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::ToggleMenubar => {
                self.show_menubar = !self.show_menubar;
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::SyncNow => {
                #[cfg(not(target_arch = "wasm32"))]
                if self.zotero_local_sync_now(cx) {
                    return;
                }
                let config = self.web_sync_config(self.zotero_api_key().unwrap_or_default());
                self.start_web_sync(config, cx);
            }
            MenuAction::RebuildSearchIndex => self.maintain_search_index(true, cx),
            MenuAction::IndexMissingFiles => self.maintain_search_index(false, cx),
            MenuAction::OpenImportDialog => {
                self.open_dialog = Some(ActiveDialog::ImportFile);
                cx.notify();
            }
            MenuAction::OpenBibFile => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.live_bib.pending_open_bib_picker = true;
                    cx.notify();
                }
                #[cfg(target_arch = "wasm32")]
                {
                    self.toast(
                        "Open .bib file",
                        Some("Standalone .bib mode requires the desktop app.".to_owned()),
                        ToastKind::Info,
                        cx,
                    );
                }
            }
            MenuAction::OpenExportDialog => {
                self.export_collection_key = None;
                self.open_dialog = Some(ActiveDialog::ExportLibrary {
                    scope: if self.selected_keys.len() > 1 {
                        format!("{} selected items", self.selected_keys.len())
                    } else {
                        "Current library".into()
                    },
                });
                cx.notify();
            }
            MenuAction::OpenSavedSearchBuilder => {
                self.saved_search_prompt_save = false;
                self.open_dialog = Some(ActiveDialog::SavedSearchBuilder);
                cx.notify();
            }
            MenuAction::OpenSavedSearchBuilderForSave => {
                self.saved_search_prompt_save = true;
                self.open_dialog = Some(ActiveDialog::SavedSearchBuilder);
                cx.notify();
            }
            MenuAction::ClearAdvancedSearch => {
                self.clear_advanced_search(cx);
            }
            MenuAction::OpenDuplicateMerge => {
                self.ensure_duplicates_loaded_async(cx);
                self.duplicate_merge = None;
                self.open_dialog = Some(ActiveDialog::DuplicateMerge);
                cx.notify();
            }
            MenuAction::OpenMergeItems(keys) => self.open_merge_items(keys, cx),
            MenuAction::OpenPluginManager => {
                self.open_dialog = Some(ActiveDialog::PluginManager);
                cx.notify();
            }
            MenuAction::OpenCustomizeCards => {
                self.open_dialog = Some(ActiveDialog::CustomizeCards);
                cx.notify();
            }
            MenuAction::OpenZoteroSignIn => {
                self.open_dialog = Some(ActiveDialog::ZoteroSignIn);
                cx.notify();
            }
            MenuAction::FindFullText(k) => {
                if self.selected_keys.len() > 1 && self.is_selected(&k) {
                    if self.guard_writable(cx) {
                        self.find_and_attach_pdfs(self.selected_keys.clone(), true, cx);
                    }
                } else {
                    self.find_full_text_for_item(&k, cx);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            MenuAction::FindPdfViaLibrary(key) => self.find_pdf_via_library(&key, cx),
            MenuAction::RetrieveMetadataForPdf(keys) => {
                self.retrieve_metadata_for_pdfs(keys, cx);
            }
            MenuAction::RetrieveMetadataFromChildPdf {
                parent_key,
                attachment_key,
            } => {
                self.retrieve_metadata_from_child_pdf(parent_key, attachment_key, cx);
            }
            MenuAction::FindReferenceUpdates(keys) => {
                self.find_reference_updates(keys, cx);
            }
            MenuAction::DuplicateItems(keys) => self.duplicate_items(keys, cx),
            MenuAction::OpenCreateParentDialog(key) => self.open_create_parent_dialog(key, cx),
            MenuAction::CopyCitationKeys(keys) => self.copy_citation_keys(&keys, cx),
            MenuAction::RefreshCitationKeys(keys) => self.bbt_refresh_citekeys(Some(keys), cx),
            MenuAction::PinCitekey(k) => {
                self.pin_citekey(&k, cx);
            }
            #[cfg(not(target_arch = "wasm32"))]
            MenuAction::RenameAttachmentFromMetadata(keys) => {
                self.rename_attachments_from_metadata(keys, cx);
            }
            #[cfg(not(target_arch = "wasm32"))]
            MenuAction::RenameAttachmentFile(keys) => self.rename_attachment_file(keys, cx),
            #[cfg(not(target_arch = "wasm32"))]
            MenuAction::ShowAttachmentFile(keys) => self.show_attachment_file(keys, cx),
            #[cfg(not(target_arch = "wasm32"))]
            MenuAction::MoveAttachmentFiles { keys, copy } => {
                self.move_attachment_files(keys, copy, None, cx);
            }
            #[cfg(not(target_arch = "wasm32"))]
            MenuAction::ConvertAttachmentToStored(keys) => {
                self.convert_attachments_to_stored(keys, cx);
            }
            #[cfg(not(target_arch = "wasm32"))]
            MenuAction::AttachNewestFile(keys) => self.attach_newest_file(keys, cx),
            #[cfg(target_arch = "wasm32")]
            MenuAction::RenameAttachmentFromMetadata(_)
            | MenuAction::RenameAttachmentFile(_)
            | MenuAction::ShowAttachmentFile(_)
            | MenuAction::MoveAttachmentFiles { .. }
            | MenuAction::ConvertAttachmentToStored(_)
            | MenuAction::AttachNewestFile(_) => self.toast(
                "File actions are not available in the browser version",
                None,
                ToastKind::Info,
                cx,
            ),
            MenuAction::RunPluginAction {
                plugin_id,
                action_id,
            } => {
                self.run_plugin_ui_action(&plugin_id, &action_id, Value::Null, cx);
            }
            MenuAction::TogglePinCollection(key) => self.toggle_pin_collection(&key, cx),
            MenuAction::OpenCollectionStylePicker { key, tab } => {
                self.open_dialog = Some(ActiveDialog::CollectionStylePicker { key, tab });
                cx.notify();
            }
            MenuAction::SetCollectionColor { key, color } => {
                self.set_collection_color(&key, color.as_deref(), cx);
            }
            MenuAction::SetCollectionIcon { key, icon } => {
                self.set_collection_icon(&key, icon.as_deref(), cx);
            }
            MenuAction::SetCollectionSection { key, section } => {
                self.set_collection_section(&key, section.as_deref(), cx);
            }
            MenuAction::OpenNewCollectionSectionDialog(assign_key) => {
                self.open_dialog = Some(ActiveDialog::NewCollectionSection {
                    assign_collection_key: assign_key,
                });
                cx.notify();
            }
            MenuAction::OpenRenameCollectionSectionDialog(name) => {
                self.open_dialog = Some(ActiveDialog::RenameCollectionSection { name });
                cx.notify();
            }
            MenuAction::DeleteCollectionSection(name) => {
                self.delete_collection_section(&name, cx);
            }
            MenuAction::SetCollectionSort(sort) => self.set_collection_sort(sort, cx),
            MenuAction::SetCollectionGroup(group) => self.set_collection_group(group, cx),
            MenuAction::MoveCollectionToTopLevel(key) => {
                self.reparent_collection(&key, None, cx);
            }
            MenuAction::ExportCollection { key, name } => {
                self.export_collection_key = Some(key);
                self.open_dialog = Some(ActiveDialog::ExportLibrary {
                    scope: format!("collection \"{name}\""),
                });
                cx.notify();
            }
            MenuAction::ConfirmDeleteCollectionAndItems { key, name } => {
                self.open_dialog =
                    Some(ActiveDialog::ConfirmDeleteCollectionAndItems { key, name });
                cx.notify();
            }
            MenuAction::EditSavedSearch(key) => {
                self.open_dialog = Some(ActiveDialog::EditSavedSearch { key });
                cx.notify();
            }
            MenuAction::DuplicateSavedSearch(key) => {
                self.duplicate_saved_search(&key, cx);
            }
            MenuAction::OpenRenameSavedSearchDialog { key, current } => {
                self.open_dialog = Some(ActiveDialog::RenameSavedSearch { key, current });
                cx.notify();
            }
            MenuAction::DeleteSavedSearch(key) => {
                if self.guard_library_writable(USER_LIBRARY, cx)
                    && let Some(name) = self.saved_search_def(&key).map(|def| def.name.clone())
                {
                    self.open_dialog = Some(ActiveDialog::ConfirmDeleteSavedSearch { key, name });
                    cx.notify();
                }
            }
            MenuAction::OpenRenameTagDialog(tag) => {
                self.open_dialog = Some(ActiveDialog::RenameTag { tag });
                cx.notify();
            }
            MenuAction::OpenMergeTagDialog(tag) => {
                self.open_dialog = Some(ActiveDialog::MergeTag { tag });
                cx.notify();
            }
            MenuAction::RemoveTagColor(tag) => {
                self.set_tag_color(&tag, None, cx);
            }
            MenuAction::OpenShortcutHelp => {
                self.open_dialog = Some(ActiveDialog::ShortcutHelp);
                cx.notify();
            }
            MenuAction::OpenWhatsNew => {
                self.open_whats_new(cx);
            }
            MenuAction::OpenDiagnosticReport => {
                self.open_dialog = Some(ActiveDialog::DiagnosticReport);
                cx.notify();
            }
            MenuAction::OpenFirstRun => {
                self.open_dialog = Some(ActiveDialog::FirstRun);
                cx.notify();
            }
            MenuAction::OpenSyncStatus => {
                self.open_dialog = Some(ActiveDialog::SyncStatus);
                cx.notify();
            }
            MenuAction::OpenUniversalCitePicker => {
                self.open_universal_cite_picker(cx);
            }
            MenuAction::OpenDocumentScanner => {
                self.open_document_scanner(cx);
            }
            MenuAction::SetCreatorType {
                item_key,
                index,
                creator_type,
            } => {
                self.set_creator_type(&item_key, index, &creator_type, cx);
            }
            MenuAction::MoveCreator {
                item_key,
                index,
                target,
            } => {
                self.move_creator(&item_key, index, target, cx);
            }
            MenuAction::MoveItemSection { section, how } => {
                self.apply_section_move(section, how, cx);
            }
            MenuAction::SplitTabVertical(companion) => {
                self.toggle_or_set_split(SplitTabOrientation::Vertical, companion, cx);
            }
            MenuAction::SplitTabHorizontal(companion) => {
                self.toggle_or_set_split(SplitTabOrientation::Horizontal, companion, cx);
            }
            MenuAction::SwapSplitPanes => {
                self.swap_split_panes(cx);
            }
            MenuAction::CloseTabSplit => {
                self.close_tab_split(cx);
            }
            MenuAction::CloseTab(tab) => match tab {
                ActiveTab::Library => {}
                ActiveTab::Reader(id) => self.close_reader_tab(&id, cx),
                ActiveTab::Note(id) => self.close_note_tab(&id, cx),
                ActiveTab::NewTab(id) => self.close_new_tab(&id, cx),
                ActiveTab::Settings => self.close_settings(cx),
            },
            MenuAction::RelateSelectedItems => self.relate_selected_items(cx),
            MenuAction::UnrelateSelectedItems => self.unrelate_selected_items(cx),
            MenuAction::Undo => {
                self.undo(cx);
            }
            MenuAction::Redo => {
                self.redo(cx);
            }
            MenuAction::NewWindow => {
                self.request_new_window(cx);
            }
            MenuAction::NewLibraryTab(target) => {
                let (lib_id, view) =
                    target.unwrap_or_else(|| (self.library_id, self.view.clone()));
                let title = self.library_tab_title(lib_id, &view);
                self.open_library_tab(lib_id, view, title, cx);
            }
            MenuAction::TogglePinTab(tab) => {
                self.toggle_pin_tab(&tab, cx);
            }
            MenuAction::ReopenClosedTab => {
                self.reopen_closed_tab(cx);
            }
            MenuAction::OpenTabsSwitcher => {
                self.open_tabs_switcher(cx);
            }
            MenuAction::Extra(extra_action) => self.run_extra_action(extra_action, previous_menu, cx),
            MenuAction::PluginMenuCommand {
                plugin_id,
                menu_id,
                entry_id,
                checked,
                context,
            } => {
                #[cfg(not(target_arch = "wasm32"))]
                self.run_plugin_menu_command(&plugin_id, &menu_id, &entry_id, checked, context);
                #[cfg(target_arch = "wasm32")]
                let _ = (plugin_id, menu_id, entry_id, checked, context);
            }
            MenuAction::Noop => {
                cx.notify();
            }
        }
    }

    pub fn add_items_to_collection(
        &mut self,
        keys: &[String],
        col_key: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        let mut added_keys = Vec::new();
        let mut failure = None;
        for k in keys {
            if let Ok(Some(det)) = get_item_detail(&*self.db, k) {
                let mut cols: Vec<String> = det
                    .data
                    .get("collections")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                if !cols.iter().any(|c| c == col_key) {
                    cols.push(col_key.to_owned());
                    let mut patch = Map::new();
                    patch.insert("collections".into(), json!(cols));
                    match patch_item(&*self.db, k, &patch) {
                        Ok(_) => added_keys.push(k.clone()),
                        Err(e) => failure = Some(e.to_string()),
                    }
                }
            }
        }
        let added = added_keys.len();
        if !added_keys.is_empty() {
            self.undo_stack.push(
                format!("Add {added} item(s) to collection"),
                crate::undo::UndoAction::CollectionMembership {
                    collection_key: col_key.to_owned(),
                    item_keys: added_keys,
                    added: true,
                },
            );
        }
        if added > 0 || self.collections.iter().any(|c| c.key == col_key) {
            self.record_recent_collection(col_key);
        }
        self.services.acknowledge_db_self_write();
        self.reload_after_write(cx);
        match failure {
            Some(e) => self.toast(
                "Could not add every item to the collection",
                Some(e),
                ToastKind::Error,
                cx,
            ),
            None => self.toast(
                format!("Added {added} item(s) to collection"),
                None,
                ToastKind::Success,
                cx,
            ),
        }
    }

    /// Relate every pair of currently selected items symmetrically.
    pub fn relate_selected_items(&mut self, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let keys: Vec<String> = dedup_keys(&self.selected_keys);
        if keys.len() < 2 {
            self.toast(
                "Select at least 2 items to relate",
                None,
                ToastKind::Info,
                cx,
            );
            return;
        }
        let (updated, errors) = relate_item_keys_in_db(&*self.db, &keys, true);
        if updated > 0 {
            let mut pairs = Vec::new();
            for i in 0..keys.len() {
                for j in (i + 1)..keys.len() {
                    pairs.push((keys[i].clone(), keys[j].clone()));
                }
            }
            self.undo_stack.push(
                format!("Relate {} items", keys.len()),
                crate::undo::UndoAction::RelatedPairs { pairs, added: true },
            );
        }
        self.services.acknowledge_db_self_write();
        self.reload_after_write(cx);
        if errors > 0 && updated == 0 {
            self.toast(
                "Couldn't relate selected items",
                Some("One or more items could not be updated.".to_owned()),
                ToastKind::Error,
                cx,
            );
        } else {
            self.toast(
                format!("Related {} items", keys.len()),
                (errors > 0).then(|| format!("{errors} item group(s) could not be updated.")),
                ToastKind::Success,
                cx,
            );
        }
    }

    /// Remove symmetric relations between every pair of currently selected items.
    pub fn unrelate_selected_items(&mut self, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let keys: Vec<String> = dedup_keys(&self.selected_keys);
        if keys.len() < 2 {
            self.toast(
                "Select at least 2 items to unrelate",
                None,
                ToastKind::Info,
                cx,
            );
            return;
        }
        let (updated, errors) = relate_item_keys_in_db(&*self.db, &keys, false);
        if updated > 0 {
            let mut pairs = Vec::new();
            for i in 0..keys.len() {
                for j in (i + 1)..keys.len() {
                    pairs.push((keys[i].clone(), keys[j].clone()));
                }
            }
            self.undo_stack.push(
                format!("Unrelate {} items", keys.len()),
                crate::undo::UndoAction::RelatedPairs {
                    pairs,
                    added: false,
                },
            );
        }
        self.services.acknowledge_db_self_write();
        self.reload_after_write(cx);
        if errors > 0 && updated == 0 {
            self.toast(
                "Couldn't unrelate selected items",
                Some("One or more items could not be updated.".to_owned()),
                ToastKind::Error,
                cx,
            );
        } else {
            self.toast(
                format!("Unrelated {} items", keys.len()),
                (errors > 0).then(|| format!("{errors} item group(s) could not be updated.")),
                ToastKind::Success,
                cx,
            );
        }
    }

    pub fn add_tag_to_items(&mut self, keys: &[String], tag: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let mut added_keys = Vec::new();
        for k in keys {
            let had_tag = get_item_detail(&*self.db, k)
                .ok()
                .flatten()
                .is_some_and(|d| d.tags.iter().any(|t| t.tag == tag));
            if add_tags(&*self.db, k, &[tag.to_owned()]).is_ok() && !had_tag {
                added_keys.push(k.clone());
            }
        }
        let count = added_keys.len();
        if !added_keys.is_empty() {
            self.undo_stack.push(
                format!("Tag {count} item(s) with #{tag}"),
                crate::undo::UndoAction::TagMembership {
                    tag: tag.to_owned(),
                    item_keys: added_keys,
                    added: true,
                },
            );
        }
        self.reindex_items(keys);
        self.services.acknowledge_db_self_write();
        self.reload_after_write(cx);
        self.toast(
            format!("Tagged {count} item(s) with #{tag}"),
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn compute_citekey(&self, det: &ItemDetail) -> String {
        self.bbt_citekey(det)
    }

    /// The Pin button and menu entry: pin the item's citation key, or unpin it when pinned.
    pub fn pin_citekey(&mut self, key: &str, cx: &mut Context<Self>) {
        self.bbt_toggle_citekey_pin(key, cx);
    }

    /// "Import from Clipboard": import the reference data on the clipboard, whatever its format.
    pub fn import_from_clipboard(&mut self, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let text = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .filter(|t| !t.trim().is_empty());
        let Some(text) = text else {
            self.toast(
                "The clipboard has no text to import",
                None,
                ToastKind::Info,
                cx,
            );
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (auto_tag, auto_attach_pdfs) = (self.auto_tag, self.auto_attach_pdfs);
            self.import_text_with_options(
                text,
                None,
                "auto",
                auto_tag,
                auto_attach_pdfs,
                false,
                Some(format!(
                    "Clipboard import {}",
                    &zn_ops::maintenance::format_iso_utc(zn_ops::maintenance::now_ms())[..10]
                )),
                cx,
            );
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = text;
            self.toast(
                "Import from Clipboard is not available in browser mode",
                None,
                ToastKind::Info,
                cx,
            );
        }
    }

    pub fn import_file(&mut self, path: &str, format: &str, cx: &mut Context<Self>) {
        self.import_from_path(path, format, cx);
    }

    pub fn import_from_path(&mut self, path_str: &str, format_hint: &str, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = format_hint;
            self.toast(
                "File path import is not available in browser mode",
                Some(path_str.to_owned()),
                ToastKind::Info,
                cx,
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let p = PathBuf::from(path_str.trim());
            if !p.exists() {
                self.toast(
                    "File not found",
                    Some(path_str.to_owned()),
                    ToastKind::Error,
                    cx,
                );
                return;
            }
            let fmt_low = format_hint.trim().to_ascii_lowercase();
            let ext_low = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();

            let is_endnote_native = fmt_low == "endnote"
                || (fmt_low == "auto"
                    && matches!(ext_low.as_str(), "enl" | "enlx" | "data" | "eni"));
            if is_endnote_native {
                if let Err(e) = self.import_endnote_path(&p, cx) {
                    self.toast(
                        "EndNote library import failed",
                        Some(e),
                        ToastKind::Error,
                        cx,
                    );
                }
                return;
            }

            let is_citavi_native = fmt_low == "citavi"
                || (fmt_low == "auto" && matches!(ext_low.as_str(), "ctv6" | "ctv5" | "ctv6bak"));
            if is_citavi_native {
                if let Err(e) = self.import_citavi_path(&p, cx) {
                    self.toast(
                        "Citavi project import failed",
                        Some(e),
                        ToastKind::Error,
                        cx,
                    );
                }
                return;
            }

            let is_papers3_native = fmt_low == "papers3"
                || (fmt_low == "auto" && matches!(ext_low.as_str(), "papers3" | "papersdb"));
            if is_papers3_native {
                if let Err(e) = self.import_papers3_path(&p, cx) {
                    self.toast(
                        "Papers 3 library import failed",
                        Some(e),
                        ToastKind::Error,
                        cx,
                    );
                }
                return;
            }

            let is_sqlite_ext = matches!(ext_low.as_str(), "sqlite" | "db");
            let looks_mendeley = p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().contains("mendeley"));

            let is_encrypted_mendeley = is_sqlite_ext
                && zn_sync::import::mendeley::is_encrypted_mendeley_db(&p.to_string_lossy());

            if fmt_low == "mendeley"
                || (fmt_low == "auto" && is_sqlite_ext && (looks_mendeley || is_encrypted_mendeley))
            {
                if let Err(e) = self.import_mendeley_path(&p, cx) {
                    self.toast(
                        "Mendeley Desktop import failed",
                        Some(e),
                        ToastKind::Error,
                        cx,
                    );
                }
                return;
            }

            let is_zotero_sqlite = fmt_low == "zotero_sqlite"
                || fmt_low == "sqlite"
                || (fmt_low == "auto" && is_sqlite_ext);
            if is_zotero_sqlite {
                self.import_zotero_sqlite_path(&p, fmt_low == "auto", cx);
                return;
            }
            self.import_text_file_with_options(&p, format_hint, true, false, false, cx);
        }
    }

    pub fn export_to_path(&mut self, dest_path: &str, format: &str, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.async_ui_ops_ok() {
            if self.export_in_progress {
                self.toast("Export already in progress", None, ToastKind::Info, cx);
                return;
            }
            self.export_in_progress = true;
            let dest_owned = dest_path.to_owned();
            let format_owned = format.to_owned();
            let progress_toast = self.upsert_toast(
                None,
                "Exporting…",
                Some(dest_owned.clone()),
                ToastKind::Info,
                cx,
            );
            let scope = self.take_export_scope();
            let db_path = self.db_path.clone();
            let translators = self.translators.clone();
            let db_guard = self.services.begin_db_self_write();
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let _db_guard = db_guard;
                        let db = RusqliteBackend::open_existing(&db_path)
                            .map_err(|e| ("Export failed", format!("Could not open library: {e}")))?;
                        let keys = scope
                            .keys(&db)
                            .ok_or_else(|| ("Export failed", UNREADABLE_EXPORT.to_owned()))?;
                        let exported: Result<String, String> =
                            if format_owned == "betterbibtex" || format_owned == "betterbiblatex" {
                                let bbt_fmt = if format_owned == "betterbiblatex" {
                                    zn_bbt::types::BbtExportFormat::BetterBiblatex
                                } else {
                                    zn_bbt::types::BbtExportFormat::BetterBibtex
                                };
                                zn_services::export_bibtex_bbt(&db, Some(&keys), bbt_fmt)
                                    .map_err(|e| e.to_string())
                            } else {
                                let mut items: Vec<Value> = Vec::new();
                                for k in &keys {
                                    if let Ok(Some(det)) = get_item_detail(&db, k) {
                                        items.push(Value::Object(det.data));
                                    }
                                }
                                if translators.find_by_id(&format_owned).is_some() {
                                    translators
                                        .export_with_translator(
                                            &format_owned,
                                            &items,
                                            Default::default(),
                                        )
                                        .map(|r| r.output)
                                        .map_err(|e| e.to_string())
                                } else {
                                    zn_wasm_runtime::export_items(&items, &format_owned)
                                        .map_err(|e| e.to_string())
                                }
                            };
                        drop(db);
                        let content = exported.map_err(|e| ("Export failed", e))?;
                        std::fs::write(&dest_owned, &content)
                            .map_err(|e| ("Could not write export file", e.to_string()))?;
                        Ok::<(usize, String), (&'static str, String)>((keys.len(), dest_owned))
                    })
                    .await;
                let _ = this.update(cx, |st, cx| {
                    st.export_in_progress = false;
                    match res {
                        Ok((count, path)) => {
                            st.upsert_toast(
                                Some(progress_toast),
                                format!("Exported {count} item(s)"),
                                Some(path),
                                ToastKind::Success,
                                cx,
                            );
                        }
                        Err((title, err)) => {
                            st.upsert_toast(
                                Some(progress_toast),
                                title,
                                Some(err),
                                ToastKind::Error,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let scope = self.take_export_scope();
        let Some(keys) = scope.keys(&*self.db) else {
            self.toast(
                "Export failed",
                Some(UNREADABLE_EXPORT.to_owned()),
                ToastKind::Error,
                cx,
            );
            return;
        };
        let exported = if format == "betterbibtex" || format == "betterbiblatex" {
            let bbt_fmt = if format == "betterbiblatex" {
                zn_bbt::types::BbtExportFormat::BetterBiblatex
            } else {
                zn_bbt::types::BbtExportFormat::BetterBibtex
            };
            zn_services::export_bibtex_bbt(&*self.db, Some(&keys), bbt_fmt)
        } else {
            let mut items: Vec<Value> = Vec::new();
            for k in &keys {
                if let Ok(Some(det)) = get_item_detail(&*self.db, k) {
                    items.push(Value::Object(det.data));
                }
            }
            if self.translators.find_by_id(format).is_some() {
                self.translators
                    .export_with_translator(format, &items, Default::default())
                    .map(|r| r.output)
            } else {
                zn_wasm_runtime::export_items(&items, format)
            }
        };
        match exported {
            Ok(content) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if let Err(e) = std::fs::write(dest_path, &content) {
                        self.toast(
                            "Could not write export file",
                            Some(e.to_string()),
                            ToastKind::Error,
                            cx,
                        );
                    } else {
                        self.toast(
                            format!("Exported {} item(s)", keys.len()),
                            Some(dest_path.to_owned()),
                            ToastKind::Success,
                            cx,
                        );
                    }
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = dest_path;
                    cx.write_to_clipboard(ClipboardItem::new_string(content));
                    self.toast(
                        format!("Copied {} exported item(s) to clipboard", keys.len()),
                        None,
                        ToastKind::Success,
                        cx,
                    );
                }
            }
            Err(e) => {
                self.toast("Export failed", Some(e.to_string()), ToastKind::Error, cx);
            }
        }
    }

    /// What "Export" writes: the collection picked from its menu, else the picked items, else
    /// everything the list shows, rows not loaded yet included.
    fn take_export_scope(&mut self) -> ItemsToExport {
        if let Some(col_key) = self.export_collection_key.take() {
            return ItemsToExport::Views(vec![ListOptions {
                library: Some(self.library_id),
                collection: Some(col_key),
                ..Default::default()
            }]);
        }
        if self.selected_keys.len() > 1 {
            return ItemsToExport::Keys(self.selected_keys.clone());
        }
        if self.is_semantic_results_mode() {
            return ItemsToExport::Keys(
                self.hybrid_search_hits
                    .iter()
                    .map(|hit| hit.key.clone())
                    .collect(),
            );
        }
        match self.items_query() {
            filter_query::ItemsQuery::Fulltext { .. } => ItemsToExport::Keys(
                self.fulltext_hits
                    .iter()
                    .map(|hit| hit.key.clone())
                    .collect(),
            ),
            filter_query::ItemsQuery::List { opts, .. } => ItemsToExport::Views(vec![opts]),
            filter_query::ItemsQuery::MultiView { views, .. } => ItemsToExport::Views(views),
        }
    }

    pub fn find_full_text_for_item(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.guard_writable(cx) {
            self.find_and_attach_pdf(key.to_owned(), cx);
        }
    }

    pub fn translator_count(&self) -> usize {
        self.translators.count()
    }

    /// Parse and install a JSON plugin blocklist, auto-disabling any currently enabled plugin
    /// matched by a hard block. Returns the number of entries in the loaded blocklist.
    pub fn load_plugin_blocklist_json(
        &mut self,
        raw: &str,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        let blocklist = zn_plugin_sup::PluginBlocklist::from_json(raw)?;
        let count = blocklist.entries.len();
        let mut disabled_names = Vec::new();
        let mut disabled_in_host = false;
        for p in &mut self.plugins.plugins {
            if p.enabled
                && blocklist
                    .check_plugin(&p.id, &p.version)
                    .is_some_and(|e| e.severity == zn_plugin_sup::BlockSeverity::Hard)
            {
                p.enabled = false;
                if let Ok(mut ph) = self.plugin_host.lock() {
                    if ph.set_enabled(&p.id, false).is_ok() {
                        disabled_in_host = true;
                    }
                }
                disabled_names.push(p.name.clone());
            }
        }
        self.plugin_blocklist = blocklist;
        if !disabled_names.is_empty() {
            if disabled_in_host {
                self.sync_plugins_ui();
            }
            self.toast(
                "Blocked plugin disabled",
                Some(disabled_names.join(", ")),
                ToastKind::Error,
                cx,
            );
        }
        cx.notify();
        Ok(count)
    }

    /// Look up a plugin against the active blocklist.
    pub fn check_plugin_blocklist(
        &self,
        plugin_id: &str,
        version: &str,
    ) -> Option<&zn_plugin_sup::PluginBlocklistEntry> {
        self.plugin_blocklist.check_plugin(plugin_id, version)
    }

    pub fn toggle_plugin_enabled(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        let target = self
            .plugins
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .map(|p| (p.enabled, p.name.clone(), p.version.clone()));
        let Some((was_enabled, name, version)) = target else {
            return;
        };
        let next_enabled = !was_enabled;
        if next_enabled {
            if let Some(entry) = self.plugin_blocklist.check_plugin(plugin_id, &version) {
                if entry.severity == zn_plugin_sup::BlockSeverity::Hard {
                    self.toast(
                        "Plugin is blocked",
                        Some(format!("{name} ({version}): {}", entry.reason)),
                        ToastKind::Error,
                        cx,
                    );
                    return;
                }
            }
        }
        if let Some(p) = self.plugins.plugins.iter_mut().find(|p| p.id == plugin_id) {
            p.enabled = next_enabled;
            if let Ok(mut ph) = self.plugin_host.lock() {
                let _ = ph.set_enabled(plugin_id, next_enabled);
                if next_enabled {
                    let _ = ph.start_enabled_plugins();
                }
            }
            self.sync_plugins_ui();
            self.refresh_plugin_sections(cx);
            let state_label = if next_enabled { "enabled" } else { "disabled" };
            self.toast(
                format!("Plugin {state_label}"),
                Some(name),
                ToastKind::Info,
                cx,
            );
        }
    }

    pub fn install_plugin_from_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let install_res = self
            .plugin_host
            .lock()
            .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())
            .and_then(|mut ph| {
                ph.install_plugin_from_path(path)
                    .map_err(|err| format!("{err:#}"))
            });

        match install_res {
            Ok(summary) => {
                let name = summary.name.clone();
                let desc = if summary.version.is_empty() {
                    None
                } else {
                    Some(format!("Version {}", summary.version))
                };
                self.sync_plugins_ui();
                self.refresh_plugin_sections(cx);
                self.toast(format!("Installed {name}"), desc, ToastKind::Success, cx);
                Ok(name)
            }
            Err(err) => {
                self.toast(
                    "Could not install plugin",
                    Some(err.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(err)
            }
        }
    }

    pub fn uninstall_plugin(
        &mut self,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let uninstall_res = self
            .plugin_host
            .lock()
            .map_err(|_| "Plugin manager is currently busy. Please try again.".to_owned())
            .and_then(|mut ph| {
                ph.uninstall_plugin(plugin_id)
                    .map_err(|err| format!("{err:#}"))
            });

        match uninstall_res {
            Ok(name) => {
                self.sync_plugins_ui();
                self.refresh_plugin_sections(cx);
                self.toast(format!("Uninstalled {name}"), None, ToastKind::Success, cx);
                Ok(())
            }
            Err(err) => {
                self.toast(
                    "Could not uninstall plugin",
                    Some(err.clone()),
                    ToastKind::Error,
                    cx,
                );
                Err(err)
            }
        }
    }

    pub fn merge_duplicates_keep(
        &mut self,
        keep_key: &str,
        drop_keys: &[String],
        cx: &mut Context<Self>,
    ) {
        let to_trash: Vec<String> = drop_keys
            .iter()
            .filter(|k| k.as_str() != keep_key)
            .cloned()
            .collect();
        if !to_trash.is_empty() {
            self.set_items_deleted(&to_trash, true, cx);
            if !self.duplicates_loaded {
                self.refresh_duplicates_async(cx);
            }
            self.toast(
                "Merged duplicate set",
                Some(format!(
                    "Kept {keep_key}, trashed {} duplicate(s)",
                    to_trash.len()
                )),
                ToastKind::Success,
                cx,
            );
        }
    }

    pub fn save_pdf_annotation_note(
        &mut self,
        parent_item_key: &str,
        page_index: usize,
        kind: &str,
        color: &str,
        text: &str,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.guard_writable(cx) {
            return;
        }
        let mut data = Map::new();
        data.insert("itemType".into(), json!("note"));
        data.insert("parentItem".into(), json!(parent_item_key));
        let note_html = format!(
            "<div data-schema-version=\"9\"><p><strong>[{kind} · p.{} · {color}]</strong> {}</p>{}</div>",
            page_index + 1,
            html_escape(text),
            if comment.trim().is_empty() {
                String::new()
            } else {
                format!("<p>{}</p>", html_escape(comment))
            }
        );
        data.insert("note".into(), json!(note_html));
        let _ = create_item(
            &*self.db,
            &data,
            Some(self.library_id),
            CreateItemOptions::default(),
        );
        self.reindex_item(parent_item_key);
        self.services.acknowledge_db_self_write();
        self.reload_items_sync();
        self.load_selected_detail_sync();
        self.toast(
            "Saved PDF annotation",
            Some(format!("Page {}", page_index + 1)),
            ToastKind::Success,
            cx,
        );
    }
}

/// Serializes a [`PluginUiTree`] to JSON compatible with both `zn_wasm_runtime::PluginUiTree`
/// and `zn_ui_itempane`'s declarative plugin UI renderer (adding `"direction"` on stacks and
/// `"look": "primary"` on primary buttons alongside the canonical fields).
pub fn serialize_plugin_ui_tree(tree: &PluginUiTree) -> String {
    match serde_json::to_value(tree) {
        Ok(mut val) => {
            if let Some(root) = val.get_mut("root") {
                augment_plugin_ui_node_json(root);
            }
            serde_json::to_string(&val).unwrap_or_default()
        }
        Err(_) => String::new(),
    }
}

fn augment_plugin_ui_node_json(val: &mut Value) {
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let ty = obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if ty == "stack" {
        if let Some(horizontal) = obj.get("horizontal").and_then(Value::as_bool) {
            obj.entry("direction".to_owned()).or_insert_with(|| {
                Value::String(if horizontal { "row" } else { "column" }.to_owned())
            });
        }
        if let Some(children) = obj.get_mut("children").and_then(Value::as_array_mut) {
            for child in children {
                augment_plugin_ui_node_json(child);
            }
        }
    } else if ty == "button" && obj.get("primary").and_then(Value::as_bool) == Some(true) {
        obj.entry("look".to_owned())
            .or_insert_with(|| Value::String("primary".to_owned()));
    }
}

/// Opens a URL in the user's default system browser across Windows, macOS, and Linux.
pub fn open_browser_url(url: &str) -> Result<(), String> {
    zn_ui_theme::platform::open_external_url(url)
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Resolves a cross-platform application config directory:
/// - Windows: `%APPDATA%\<app_dir>` (fallback `%USERPROFILE%\AppData\Roaming\<app_dir>`)
/// - macOS: `$HOME/Library/Application Support/<app_dir>`
/// - Linux / Unix: `$XDG_CONFIG_HOME/<app_dir>` (fallback `$HOME/.config/<app_dir>`)
#[cfg(target_arch = "wasm32")]
pub fn platform_config_dir(_app_dir: &str) -> Option<PathBuf> {
    None
}

/// Resolves a cross-platform application config directory. `ZN_CONFIG_DIR` (set and not blank)
/// wins on every platform: it is Zinc's own folder (`zotero-next-gpui`) as-is, and any other
/// `app_dir` (the legacy `zotero-next-gpui-rs` and `zotero-next` folders) is looked up inside it, so
/// an isolated run never reads the real user's legacy files. Otherwise:
/// - Windows: `%APPDATA%\<app_dir>` (fallback `%USERPROFILE%\AppData\Roaming\<app_dir>`)
/// - macOS: `$HOME/Library/Application Support/<app_dir>`
/// - Linux / Unix: `$XDG_CONFIG_HOME/<app_dir>` (fallback `$HOME/.config/<app_dir>`)
#[cfg(not(target_arch = "wasm32"))]
pub fn platform_config_dir(app_dir: &str) -> Option<PathBuf> {
    if let Some(root) = zn_ui_theme::platform::config_dir_override() {
        return Some(zn_ui_theme::platform::override_app_dir(&root, app_dir));
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join(app_dir));
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("AppData")
                        .join("Roaming")
                        .join(app_dir),
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("Library")
                        .join("Application Support")
                        .join(app_dir),
                );
            }
        }
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join(app_dir));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join(".config").join(app_dir));
            }
        }
    }
    None
}

/// The library the app opens when no `--db` is given: `ZN_DB`, else `library.sqlite` in the
/// user config dir. The path may not exist yet.
#[cfg(not(target_arch = "wasm32"))]
pub fn default_user_db_path() -> Option<PathBuf> {
    if let Ok(env) = std::env::var("ZN_DB") {
        let trimmed = env.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    platform_config_dir("zotero-next").map(|dir| dir.join("library.sqlite"))
}

/// Resolves the cross-platform preferences JSON path:
/// - Windows: `%APPDATA%\zotero-next-gpui\prefs.json`
/// - macOS: `$HOME/Library/Application Support/zotero-next-gpui/prefs.json`
/// - Linux / Unix: `$XDG_CONFIG_HOME/zotero-next-gpui/prefs.json` or `$HOME/.config/zotero-next-gpui/prefs.json`
pub fn prefs_path() -> Option<PathBuf> {
    platform_config_dir("zotero-next-gpui").map(|dir| dir.join("prefs.json"))
}

#[cfg(not(target_arch = "wasm32"))]
fn prefs_file_path() -> Option<PathBuf> {
    prefs_path()
}

/// Resolves the cross-platform read-state JSON path (`<config_dir>/read-state.json`).
/// Returns `None` in demo mode, on `wasm32`, or when `ZN_READ_STATE=off`.
#[cfg(target_arch = "wasm32")]
pub fn read_state_path(_is_demo: bool) -> Option<PathBuf> {
    None
}

/// Resolves the cross-platform read-state JSON path (`<config_dir>/read-state.json`).
/// Returns `None` in demo mode or when `ZN_READ_STATE=off`.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_state_path(is_demo: bool) -> Option<PathBuf> {
    if let Ok(env) = std::env::var("ZN_READ_STATE") {
        let trimmed = env.trim();
        if trimmed == "off" {
            return None;
        }
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if is_demo {
        return None;
    }
    platform_config_dir("zotero-next-gpui").map(|dir| dir.join("read-state.json"))
}

/// Loads persisted read item keys from `path`, gracefully handling missing or malformed files.
#[cfg(target_arch = "wasm32")]
pub fn load_read_keys_from(_path: &Path) -> HashSet<String> {
    HashSet::new()
}

/// Loads the item keys marked read from `path`, gracefully handling missing or malformed files.
/// Reads the old app's file as well as Zinc's first format.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_read_keys_from(path: &Path) -> HashSet<String> {
    read_state::load_read_state(path)
        .map(|file| {
            file.items
                .into_iter()
                .filter(|(_, read)| *read)
                .map(|(key, _)| key)
                .collect()
        })
        .unwrap_or_default()
}

/// Atomically persists `keys` to `path` via a sibling temp file + rename so read marks
/// made just before exit are never lost or half-written (no-op on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub fn save_read_keys_atomic(_path: &Path, _keys: &HashSet<String>) -> std::io::Result<()> {
    Ok(())
}

/// Atomically persists `keys` as the read items of `path` via a sibling temp file + rename so
/// read marks made just before exit are never lost or half-written. The file keeps the old
/// app's format; the install time and the items marked unread already in it stay.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_read_keys_atomic(path: &Path, keys: &HashSet<String>) -> std::io::Result<()> {
    let mut file = read_state::load_read_state(path).unwrap_or_else(|| read_state::ReadStateFile {
        installed_at: zn_ops::maintenance::format_iso_utc(zn_ops::maintenance::now_ms()),
        enabled: true,
        items: Default::default(),
    });
    file.items.retain(|key, read| !*read && !keys.contains(key));
    for key in keys {
        file.items.insert(key.clone(), true);
    }
    read_state::save_read_state(path, &file)
}

#[cfg(target_arch = "wasm32")]
fn load_prefs(_is_demo: bool) -> LoadedPrefs {
    LoadedPrefs {
        prefs: PersistedPrefs::default(),
        existed: false,
        problem: None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_prefs(is_demo: bool) -> LoadedPrefs {
    // A demo never saves, so it leaves a broken file for the real app to report.
    if let Some(loaded) = prefs_file_path().and_then(|path| read_prefs_file(&path, !is_demo)) {
        return loaded;
    }
    // Backward-compatible fallback for older Windows builds that stored prefs under zotero-next-gpui-rs.
    if let Some(legacy_dir) = platform_config_dir("zotero-next-gpui-rs") {
        let legacy_path = legacy_dir.join("prefs.json");
        if let Ok(raw) = std::fs::read_to_string(legacy_path) {
            if let Ok(prefs) = serde_json::from_str(&raw) {
                return LoadedPrefs {
                    prefs,
                    existed: true,
                    problem: None,
                };
            }
        }
    }
    LoadedPrefs {
        prefs: PersistedPrefs::default(),
        existed: false,
        problem: None,
    }
}

/// Read the preferences file at `path`; `None` when there is none. A file that does not parse is
/// renamed to `prefs.json.bad` (with `move_aside`), so the next save cannot destroy it.
#[cfg(not(target_arch = "wasm32"))]
fn read_prefs_file(path: &Path, move_aside: bool) -> Option<LoadedPrefs> {
    let parsed = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<PersistedPrefs>(&bytes).map_err(|_| true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => Err(false),
    };
    let (prefs, problem) = match parsed {
        Ok(prefs) => (prefs, None),
        Err(_) if !move_aside => (PersistedPrefs::default(), None),
        Err(unparsable) => {
            let kept = path.with_extension("json.bad");
            let problem = if unparsable && std::fs::rename(path, &kept).is_ok() {
                PrefsProblem::MovedAside(kept)
            } else {
                PrefsProblem::Unreadable
            };
            (PersistedPrefs::default(), Some(problem))
        }
    };
    Some(LoadedPrefs {
        prefs,
        existed: true,
        problem,
    })
}

/// Finds an attachment's file inside this library's own `storage/<key>/` folder (next to the
/// library database). Tries the recorded file name first, then the only web page, e-book or PDF
/// in that folder.
#[cfg(target_arch = "wasm32")]
pub fn locate_stored_attachment_file(
    _db_path: &str,
    _key: &str,
    _filename: Option<&str>,
) -> Option<String> {
    None
}

fn dedup_keys(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    raw.iter()
        .filter(|k| !k.is_empty() && seen.insert((*k).clone()))
        .cloned()
        .collect()
}

/// Apply symmetric add (`add = true`) or remove (`add = false`) relations across every pair in
/// `keys`. Returns `(succeeded_calls, failed_calls)`.
fn relate_item_keys_in_db(db: &dyn SqlBackend, keys: &[String], add: bool) -> (usize, usize) {
    if keys.len() < 2 {
        return (0, 0);
    }
    let mut ok = 0usize;
    let mut err = 0usize;
    for i in 0..keys.len() - 1 {
        let res = if add {
            zn_db::db::items::add_related(db, &keys[i], &keys[i + 1..])
        } else {
            zn_db::db::items::remove_related(db, &keys[i], &keys[i + 1..])
        };
        match res {
            Ok(_) => ok += 1,
            Err(_) => err += 1,
        }
    }
    (ok, err)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_safe_storage_key(key: &str) -> bool {
    !key.is_empty()
        && key != "."
        && key != ".."
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(not(target_arch = "wasm32"))]
fn is_safe_storage_filename(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '\0' | ':'))
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn locate_file_in_storage_dir(
    storage_dir: &Path,
    key: &str,
    filename: Option<&str>,
) -> Option<String> {
    if !is_safe_storage_key(key) {
        return None;
    }
    let dir = storage_dir.join(key);
    if !dir.starts_with(storage_dir) {
        return None;
    }
    let canon_storage = std::fs::canonicalize(storage_dir).ok()?;
    let canon_dir = std::fs::canonicalize(&dir).ok()?;
    if !canon_dir.starts_with(&canon_storage) {
        return None;
    }
    if let Some(name) = filename
        .map(str::trim)
        .map(|n| n.strip_prefix("storage:").unwrap_or(n).trim())
        .filter(|n| !n.is_empty())
    {
        if !is_safe_storage_filename(name) {
            return None;
        }
        let candidate = dir.join(name);
        if !candidate.starts_with(&dir) {
            return None;
        }
        if candidate.is_file() {
            let canon_candidate = std::fs::canonicalize(&candidate).ok()?;
            if canon_candidate.starts_with(&canon_dir)
                && canon_candidate.starts_with(&canon_storage)
            {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && !p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.'))
                && std::fs::canonicalize(p)
                    .is_ok_and(|c| c.starts_with(&canon_dir) && c.starts_with(&canon_storage))
        })
        .collect();
    files.sort();
    let wanted = ["html", "htm", "xhtml", "xht", "mhtml", "mht", "epub", "pdf"];
    let pick = files
        .iter()
        .find(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| wanted.contains(&e.to_ascii_lowercase().as_str()))
        })
        .or_else(|| files.first())?;
    Some(pick.to_string_lossy().into_owned())
}

#[cfg(not(target_arch = "wasm32"))]
fn zotero_storage_dir_for(db_path: &str) -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("ZN_ZOTERO_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("storage"));
        }
    }
    if let Some(dir) = zn_db::files::storage::read_config(Some(db_path))
        .zotero_data_dir
        .filter(|d| !d.trim().is_empty())
    {
        return Some(PathBuf::from(dir).join("storage"));
    }
    static AUTO_ZOTERO_DIR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let auto = AUTO_ZOTERO_DIR
        .get_or_init(|| zn_sync::zotero_db::names::find_zotero_data_dir(None));
    if auto.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(auto).join("storage"))
}

/// Finds an attachment's file inside this library's own `storage/<key>/` folder (next to the
/// library database), falling back to Zotero's `storage/<key>/` folder when synced from Zotero.
/// Tries the recorded file name first, then the first web page, e-book, or PDF in that folder.
#[cfg(not(target_arch = "wasm32"))]
pub fn locate_stored_attachment_file(
    db_path: &str,
    key: &str,
    filename: Option<&str>,
) -> Option<String> {
    let db_path = db_path.trim();
    if db_path.is_empty() || db_path == ":memory:" || key.is_empty() {
        return None;
    }
    let own_storage = Path::new(db_path).parent()?.join("storage");
    if let Some(found) = locate_file_in_storage_dir(&own_storage, key, filename) {
        return Some(found);
    }
    if let Some(zotero_storage) = zotero_storage_dir_for(db_path) {
        if zotero_storage != own_storage {
            if let Some(found) = locate_file_in_storage_dir(&zotero_storage, key, filename) {
                return Some(found);
            }
        }
    }
    None
}

/// Fallible inner helper for [`resolve_attachment_path_in`] so thread-local read-only callers
/// can distinguish a SQLite error (stale/rotated connection) from a legitimate `Ok(None)`.
fn resolve_attachment_path_in_checked(
    db: &dyn SqlBackend,
    db_path: &str,
    attachments_base_dir: Option<&str>,
    att_key: &str,
) -> zn_base::error::CoreResult<Option<String>> {
    let row = get_attachment_with_base(db, att_key, attachments_base_dir)?;
    let stored_candidate = row.as_ref().is_some_and(|r| r.link_mode != "linked_url");
    let row_path = row.and_then(|r| r.path);
    let storage_prefix_name = row_path
        .as_deref()
        .and_then(|p| p.strip_prefix("storage:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if row_path.is_some() && storage_prefix_name.is_none() {
        return Ok(row_path);
    }
    let detail = get_item_detail(db, att_key)?;
    let stored = if stored_candidate {
        let filename_hint = detail
            .as_ref()
            .and_then(|d| d.data.get("filename").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or(storage_prefix_name);
        locate_stored_attachment_file(db_path, att_key, filename_hint.as_deref())
    } else {
        None
    };
    Ok(stored.or(row_path).or_else(|| {
        detail?
            .data
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }))
}

/// The local file of attachment `att_key` in `db`: the recorded path, else the file in this
/// library's own `storage/<key>/` folder, else the item's `path` field. The item's fields are
/// read only when the attachment row records no path.
fn resolve_attachment_path_in(
    db: &dyn SqlBackend,
    db_path: &str,
    attachments_base_dir: Option<&str>,
    att_key: &str,
) -> Option<String> {
    resolve_attachment_path_in_checked(db, db_path, attachments_base_dir, att_key)
        .ok()
        .flatten()
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static READONLY_ATTACHMENT_DB: RefCell<Option<(String, RusqliteBackend)>> = const { RefCell::new(None) };
}

/// [`AppState::resolve_attachment_path`] on a read-only connection to the library file at
/// `db_path`, for background threads that cannot read the app state.
///
/// Reuses a thread-local read-only SQLite connection keyed by `db_path` (reopening if `db_path`
/// differs or a query fails) so fallback unhinted lookups avoid per-thumbnail open/close overhead.
#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_attachment_path_from_db_file(
    db_path: &str,
    attachments_base_dir: Option<&str>,
    att_key: &str,
) -> Option<String> {
    let db_path_trimmed = db_path.trim();
    if db_path_trimmed.is_empty() || db_path_trimmed == ":memory:" {
        return None;
    }
    READONLY_ATTACHMENT_DB.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            let db = RusqliteBackend::open_readonly(db_path_trimmed).ok()?;
            return resolve_attachment_path_in(&db, db_path_trimmed, attachments_base_dir, att_key);
        };
        let needs_open = guard
            .as_ref()
            .is_none_or(|(cached_path, _)| cached_path != db_path_trimmed);
        if needs_open {
            *guard = None;
            let db = RusqliteBackend::open_readonly(db_path_trimmed).ok()?;
            *guard = Some((db_path_trimmed.to_owned(), db));
        }
        if let Some((_, db)) = guard.as_ref() {
            if let Ok(found) = resolve_attachment_path_in_checked(
                db,
                db_path_trimmed,
                attachments_base_dir,
                att_key,
            ) {
                return found;
            }
        }
        *guard = None;
        let db = RusqliteBackend::open_readonly(db_path_trimmed).ok()?;
        let found = resolve_attachment_path_in(&db, db_path_trimmed, attachments_base_dir, att_key);
        *guard = Some((db_path_trimmed.to_owned(), db));
        found
    })
}

/// Zero-SQLite attachment path resolver that uses `PrimaryAttachment.path` when available
/// (`storage:<filename>`, `attachments:<rel>`, or literal path), falling back to
/// [`resolve_attachment_path_from_db_file`] only when no hint is available or a `storage:` file
/// cannot be located directly.
#[cfg(not(target_arch = "wasm32"))]
pub fn resolve_hinted_attachment_path(
    db_path: &str,
    attachments_base_dir: Option<&str>,
    att_key: &str,
    raw_path_hint: Option<&str>,
) -> Option<String> {
    if let Some(raw) = raw_path_hint.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(storage_rel) = raw.strip_prefix("storage:") {
            let name = storage_rel.trim();
            if !name.is_empty() {
                if let Some(found) = locate_stored_attachment_file(db_path, att_key, Some(name)) {
                    return Some(found);
                }
            }
        } else {
            return zn_db::db::attachments::resolve_stored_path_with_base(
                Some(raw),
                attachments_base_dir,
            );
        }
    }
    resolve_attachment_path_from_db_file(db_path, attachments_base_dir, att_key)
}

#[cfg(target_arch = "wasm32")]
fn find_sample_pdf() -> Option<String> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn find_sample_pdf() -> Option<String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(gpui_rs_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        let candidate = gpui_rs_root.join("assets").join("demo-article.pdf");
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    static EMBEDDED_DEMO_PDF: &[u8] = include_bytes!("../../../assets/demo-article.pdf");
    let temp_pdf = std::env::temp_dir().join("zinc-demo-article.pdf");
    let existing_len = std::fs::metadata(&temp_pdf).ok().map(|m| m.len());
    if existing_len != Some(EMBEDDED_DEMO_PDF.len() as u64)
        && std::fs::write(&temp_pdf, EMBEDDED_DEMO_PDF).is_err()
    {
        return None;
    }
    Some(temp_pdf.to_string_lossy().into_owned())
}

fn to_db_search_operator(field: &str, op: &str) -> &'static str {
    match op {
        "contains" => "contains",
        "doesNotContain" => "doesNotContain",
        "is" => "is",
        "isNot" => "isNot",
        "startsWith" | "beginsWith" => "beginsWith",
        "greaterThan" | "isAfter" => {
            if matches!(field, "year" | "date" | "dateAdded" | "dateModified") {
                "isAfter"
            } else {
                "contains"
            }
        }
        "lessThan" | "isBefore" => {
            if matches!(field, "year" | "date" | "dateAdded" | "dateModified") {
                "isBefore"
            } else {
                "contains"
            }
        }
        _ => "contains",
    }
}

fn saved_search_from_db(s: zn_search::searches::types::SavedSearch) -> SavedSearchDef {
    SavedSearchDef {
        key: s.key,
        name: s.name,
        match_all: s.options.match_mode == MatchMode::All,
        conditions: s
            .conditions
            .into_iter()
            .map(|c| SavedSearchCondition {
                field: c.field,
                operator: saved_search_full::editor_operator(c.operator).to_owned(),
                value: c.value,
            })
            .collect(),
        options: saved_search_full::options_from_engine(s.options),
    }
}

/// Evaluate a single saved-search condition against an `ItemSummary`.
/// Supports fields: `title`, `creator`, `tag`, `year`, `publicationTitle`, `itemType`, `DOI`, `abstractNote`, `extra`.
/// Supports operators: `contains`, `doesNotContain`, `is`, `isNot`, `startsWith` (and `beginsWith`),
/// `greaterThan` (and `isAfter`), `lessThan` (and `isBefore`).
pub fn item_matches_condition(item: &ItemSummary, cond: &SavedSearchCondition) -> bool {
    let needle = cond.value.trim();
    if needle.is_empty() {
        return true;
    }
    let needle_low = needle.to_ascii_lowercase();
    let op = cond.operator.as_str();

    // Numeric comparison for year when operator is greaterThan / lessThan / isAfter / isBefore
    if cond.field == "year" {
        let item_year = item.year;
        let target_year = needle.parse::<i64>().ok();
        match op {
            "greaterThan" | "isAfter" => {
                return match (item_year, target_year) {
                    (Some(y), Some(t)) => y > t,
                    _ => false,
                };
            }
            "lessThan" | "isBefore" => {
                return match (item_year, target_year) {
                    (Some(y), Some(t)) => y < t,
                    _ => false,
                };
            }
            "is" => {
                return match (item_year, target_year) {
                    (Some(y), Some(t)) => y == t,
                    _ => false,
                };
            }
            "isNot" => {
                return match (item_year, target_year) {
                    (Some(y), Some(t)) => y != t,
                    (None, Some(_)) => true,
                    _ => false,
                };
            }
            _ => {}
        }
    }

    // Multi-valued fields: tag & creator
    if cond.field == "tag" {
        let tags: Vec<String> = item
            .tags
            .as_ref()
            .map(|ts| ts.iter().map(|t| t.tag.to_ascii_lowercase()).collect())
            .unwrap_or_default();
        return match op {
            "contains" => tags.iter().any(|t| t.contains(&needle_low)),
            "doesNotContain" => !tags.iter().any(|t| t.contains(&needle_low)),
            "is" => tags.iter().any(|t| t == &needle_low),
            "isNot" => !tags.iter().any(|t| t == &needle_low),
            "startsWith" | "beginsWith" => tags.iter().any(|t| t.starts_with(&needle_low)),
            "greaterThan" | "isAfter" => tags.iter().any(|t| t.as_str() > needle_low.as_str()),
            "lessThan" | "isBefore" => tags.iter().any(|t| t.as_str() < needle_low.as_str()),
            _ => tags.iter().any(|t| t.contains(&needle_low)),
        };
    }

    if cond.field == "creator" {
        let mut names: Vec<String> = item
            .creators
            .as_ref()
            .map(|cs| cs.iter().map(|c| c.to_ascii_lowercase()).collect())
            .unwrap_or_default();
        if !item.creators_summary.is_empty() {
            names.push(item.creators_summary.to_ascii_lowercase());
        }
        return match op {
            "contains" => names.iter().any(|c| c.contains(&needle_low)),
            "doesNotContain" => !names.iter().any(|c| c.contains(&needle_low)),
            "is" => names.iter().any(|c| c == &needle_low),
            "isNot" => !names.iter().any(|c| c == &needle_low),
            "startsWith" | "beginsWith" => names.iter().any(|c| c.starts_with(&needle_low)),
            "greaterThan" | "isAfter" => names.iter().any(|c| c.as_str() > needle_low.as_str()),
            "lessThan" | "isBefore" => names.iter().any(|c| c.as_str() < needle_low.as_str()),
            _ => names.iter().any(|c| c.contains(&needle_low)),
        };
    }

    let field_val: String = match cond.field.as_str() {
        "title" => item.title.clone(),
        "year" => item.year.map(|y| y.to_string()).unwrap_or_default(),
        "publicationTitle" | "publication" => item
            .publication
            .clone()
            .or_else(|| {
                item.fields
                    .as_ref()
                    .and_then(|f| f.get("publicationTitle"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default(),
        "itemType" => item.item_type.clone(),
        "DOI" | "doi" => item
            .fields
            .as_ref()
            .and_then(|f| f.get("DOI"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "abstractNote" => item
            .fields
            .as_ref()
            .and_then(|f| f.get("abstractNote"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "extra" => item
            .fields
            .as_ref()
            .and_then(|f| f.get("extra"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        other => item
            .fields
            .as_ref()
            .and_then(|f| f.get(other))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    };
    let hay = field_val.to_ascii_lowercase();

    match op {
        "contains" => hay.contains(&needle_low),
        "doesNotContain" => !hay.contains(&needle_low),
        "is" => hay == needle_low,
        "isNot" => hay != needle_low,
        "startsWith" | "beginsWith" => hay.starts_with(&needle_low),
        "greaterThan" | "isAfter" => {
            if let (Ok(a), Ok(b)) = (hay.parse::<f64>(), needle_low.parse::<f64>()) {
                a > b
            } else {
                !hay.is_empty() && hay.as_str() > needle_low.as_str()
            }
        }
        "lessThan" | "isBefore" => {
            if let (Ok(a), Ok(b)) = (hay.parse::<f64>(), needle_low.parse::<f64>()) {
                a < b
            } else {
                !hay.is_empty() && hay.as_str() < needle_low.as_str()
            }
        }
        _ => hay.contains(&needle_low),
    }
}

/// Evaluate whether an item matches a multi-condition `SavedSearchDef`.
pub fn item_matches_saved_search(item: &ItemSummary, def: &SavedSearchDef) -> bool {
    let active: Vec<&SavedSearchCondition> = def
        .conditions
        .iter()
        .filter(|c| !c.value.trim().is_empty())
        .collect();
    if active.is_empty() {
        return false;
    }
    if def.match_all {
        active.iter().all(|c| item_matches_condition(item, c))
    } else {
        active.iter().any(|c| item_matches_condition(item, c))
    }
}

/// Filter a slice of items by a `SavedSearchDef`.
pub fn evaluate_saved_search(def: &SavedSearchDef, items: &[ItemSummary]) -> Vec<ItemSummary> {
    items
        .iter()
        .filter(|it| item_matches_saved_search(it, def))
        .cloned()
        .collect()
}

/// `list_items` caps one request at 1,000 rows, so full loads walk the view in pages.
const ITEM_PAGE_SIZE: i64 = 1000;
/// First synchronous page when the rest of the view is loaded in the background.
#[cfg(not(target_arch = "wasm32"))]
const FIRST_PAGE_ITEMS: i64 = 500;
/// Quick near-viewport buffer sent first by `spawn_background_hydration` so an immediate flick
/// scroll has rows right after first paint.
#[cfg(not(target_arch = "wasm32"))]
const BG_HYDRATE_FIRST_BATCH_ITEMS: i64 = FIRST_PAGE_ITEMS;
/// Target coalesced size for subsequent `spawn_background_hydration` batches so a 12k+ library
/// merges in 1-2 UI rebuilds instead of 13 consecutive 1,000-row rebuild storms.
#[cfg(not(target_arch = "wasm32"))]
const BG_HYDRATE_BATCH_ITEMS: usize = 15_000;

/// Walk the view described by `opts` page by page, handing each page (with its starting row and
/// the reported total) to `on_page`; stop early when it returns `false`. Returns the reported
/// total, or `None` when the first page fails. A failing later page ends the walk quietly.
fn list_item_pages(
    db: &dyn SqlBackend,
    opts: &mut ListOptions,
    mut on_page: impl FnMut(i64, Vec<ItemSummary>, i64) -> bool,
) -> Option<i64> {
    opts.limit = Some(ITEM_PAGE_SIZE);
    let mut total = 0i64;
    let mut offset = 0i64;
    loop {
        opts.offset = Some(offset);
        let page = match list_items(db, opts) {
            Ok(p) => p,
            Err(_) if offset > 0 => return Some(total),
            Err(_) => return None,
        };
        total = page.total;
        let n = page.items.len() as i64;
        if !on_page(offset, page.items, total) {
            return Some(total);
        }
        offset += n;
        if n == 0 || offset >= total {
            return Some(total);
        }
    }
}

/// Load every item of the view described by `opts` (all pages). Returns the items and the
/// reported total, or `None` when the first page fails. A failing later page keeps what loaded.
fn list_all_items(db: &dyn SqlBackend, opts: &mut ListOptions) -> Option<(Vec<ItemSummary>, i64)> {
    let mut items: Vec<ItemSummary> = Vec::new();
    let total = list_item_pages(db, opts, |_, page, _| {
        items.extend(page);
        true
    })?;
    Some((items, total))
}

/// The keys of every item of the view described by `opts`. Unlike [`list_all_items`] a failed
/// page gives `None`: a delete or an export must not act on a silently shortened list.
fn list_every_key(db: &dyn SqlBackend, opts: &mut ListOptions) -> Option<Vec<String>> {
    let (items, total) = list_all_items(db, opts)?;
    (items.len() as i64 >= total).then(|| items.into_iter().map(|item| item.key).collect())
}

const UNREADABLE_EXPORT: &str = "The items to export could not all be read.";

/// The items one export writes.
enum ItemsToExport {
    Keys(Vec<String>),
    Views(Vec<ListOptions>),
}

impl ItemsToExport {
    fn keys(self, db: &dyn SqlBackend) -> Option<Vec<String>> {
        match self {
            Self::Keys(keys) => Some(keys),
            Self::Views(views) => {
                let mut seen = HashSet::new();
                let mut keys = Vec::new();
                for mut opts in views {
                    for key in list_every_key(db, &mut opts)? {
                        if seen.insert(key.clone()) {
                            keys.push(key);
                        }
                    }
                }
                Some(keys)
            }
        }
    }
}

fn compute_groups_from_items(items: &[ItemSummary], group_by: GroupBy) -> Vec<ItemGroup> {
    if group_by == GroupBy::None {
        return Vec::new();
    }
    let mut order: Vec<Option<String>> = Vec::new();
    let mut counts: HashMap<Option<String>, i64> = HashMap::new();
    for it in items {
        let key: Option<String> = match group_by {
            GroupBy::None => None,
            GroupBy::Year => it.year.map(|y| y.to_string()),
            GroupBy::ItemType => Some(it.item_type.clone()),
            GroupBy::Publication => it.publication.clone().filter(|s| !s.is_empty()),
            GroupBy::FirstAuthor => {
                let first = it
                    .creators
                    .as_ref()
                    .and_then(|c| c.first())
                    .cloned()
                    .unwrap_or_else(|| it.creators_summary.clone());
                if first.trim().is_empty() {
                    None
                } else {
                    Some(first)
                }
            }
            GroupBy::DateAdded => {
                let d: String = it.date_added.chars().take(10).collect();
                if d.is_empty() { None } else { Some(d) }
            }
            GroupBy::DateModified => it
                .fields
                .as_ref()
                .and_then(|f| f.get("dateModified"))
                .and_then(Value::as_str)
                .map(|s| s.chars().take(10).collect::<String>())
                .filter(|s| !s.is_empty()),
            GroupBy::HasPdf => Some(if it.primary_attachment.is_some() {
                "Has PDF".into()
            } else {
                "No PDF".into()
            }),
            GroupBy::Language => it
                .fields
                .as_ref()
                .and_then(|f| f.get("language"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            GroupBy::Publisher => it
                .fields
                .as_ref()
                .and_then(|f| f.get("publisher"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        };
        if !counts.contains_key(&key) {
            order.push(key.clone());
        }
        *counts.entry(key).or_insert(0) += 1;
    }
    order
        .into_iter()
        .map(|value| {
            let count = counts.get(&value).copied().unwrap_or(0);
            ItemGroup { value, count }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_db::db::items::ItemTag;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn broad_quick_search_keeps_all_keys_across_pages() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "WITH RECURSIVE ids(n) AS (
                 VALUES (0) UNION ALL SELECT n + 1 FROM ids WHERE n < 1002
             )
             INSERT INTO items (key, item_type, title, data, date_added, date_modified)
             SELECT printf('ITEM%04d', n), 'book', printf('The study %04d', n),
                    json_object('itemType', 'book', 'title', printf('The study %04d', n)),
                    '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z'
             FROM ids",
            &[],
        )
        .unwrap();
        let mut opts = ListOptions {
            q: Some("the".into()),
            qmode: Some("fields".into()),
            sort: Some("title".into()),
            dir: Some("desc".into()),
            limit: Some(2),
            ..Default::default()
        };

        let page = list_items(&db, &opts).unwrap();
        let page_keys: Vec<_> = page.items.iter().map(|item| item.key.as_str()).collect();
        assert_eq!(page.total, 1003);
        assert_eq!(page_keys, ["ITEM1002", "ITEM1001"]);

        let (items, total) = list_all_items(&db, &mut opts).unwrap();
        let keys: Vec<_> = items.into_iter().map(|item| item.key).collect();
        let expected: Vec<_> = (0..1003).rev().map(|n| format!("ITEM{n:04}")).collect();
        assert_eq!(total, 1003);
        assert_eq!(keys, expected);
    }

    fn sample_items() -> Vec<ItemSummary> {
        let mut f1 = Map::new();
        f1.insert("DOI".into(), json!("10.1038/s41586-024-00001-x"));
        f1.insert(
            "abstractNote".into(),
            json!("Deep learning for liver transplant outcomes."),
        );
        f1.insert("extra".into(), json!("Citation Key: smith2024deep"));

        let mut f2 = Map::new();
        f2.insert("DOI".into(), json!("10.1126/science.abc123"));
        f2.insert(
            "abstractNote".into(),
            json!("Climate modeling across Arctic basins."),
        );
        f2.insert("extra".into(), json!("PMID: 99887766"));

        vec![
            ItemSummary {
                key: "ITEM0001".into(),
                item_type: "journalArticle".into(),
                title: "Deep Learning in Hepatology".into(),
                creators_summary: "Smith et al.".into(),
                year: Some(2024),
                publication: Some("Nature".into()),
                date_added: "2024-05-01T10:00:00Z".into(),
                primary_attachment: None,
                attachment_count: 1,
                note_count: 0,
                fields: Some(f1),
                creators: Some(vec!["Jane Smith".into(), "Alan Jones".into()]),
                tags: Some(vec![
                    ItemTag {
                        tag: "ML".into(),
                        tag_type: 0,
                    },
                    ItemTag {
                        tag: "Hepatology".into(),
                        tag_type: 0,
                    },
                ]),
            },
            ItemSummary {
                key: "ITEM0002".into(),
                item_type: "book".into(),
                title: "Arctic Climate Systems".into(),
                creators_summary: "Lin".into(),
                year: Some(2019),
                publication: Some("Science Press".into()),
                date_added: "2020-02-01T10:00:00Z".into(),
                primary_attachment: None,
                attachment_count: 0,
                note_count: 2,
                fields: Some(f2),
                creators: Some(vec!["Mei Lin".into()]),
                tags: Some(vec![ItemTag {
                    tag: "Climate".into(),
                    tag_type: 0,
                }]),
            },
        ]
    }

    #[test]
    fn saved_search_match_all_and_match_any_multi_condition() {
        let items = sample_items();

        // Match ALL: title contains "deep" AND year > 2020 AND tag is "ml"
        let def_all = SavedSearchDef {
            key: "SS1".into(),
            name: "Recent Deep ML".into(),
            match_all: true,
            options: SavedSearchOptions::default(),
            conditions: vec![
                SavedSearchCondition {
                    field: "title".into(),
                    operator: "contains".into(),
                    value: "deep".into(),
                },
                SavedSearchCondition {
                    field: "year".into(),
                    operator: "greaterThan".into(),
                    value: "2020".into(),
                },
                SavedSearchCondition {
                    field: "tag".into(),
                    operator: "is".into(),
                    value: "ml".into(),
                },
            ],
        };
        let hits = evaluate_saved_search(&def_all, &items);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "ITEM0001");

        // Match ANY: itemType is book OR DOI startsWith "10.1038"
        let def_any = SavedSearchDef {
            key: "SS2".into(),
            name: "Books or Nature".into(),
            match_all: false,
            options: SavedSearchOptions::default(),
            conditions: vec![
                SavedSearchCondition {
                    field: "itemType".into(),
                    operator: "is".into(),
                    value: "book".into(),
                },
                SavedSearchCondition {
                    field: "DOI".into(),
                    operator: "startsWith".into(),
                    value: "10.1038".into(),
                },
            ],
        };
        let hits = evaluate_saved_search(&def_any, &items);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn saved_search_covers_all_fields_and_operators() {
        let items = sample_items();

        // creator contains, abstractNote contains, extra contains, year lessThan, doesNotContain, isNot
        assert!(item_matches_condition(
            &items[0],
            &SavedSearchCondition {
                field: "creator".into(),
                operator: "contains".into(),
                value: "smith".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[0],
            &SavedSearchCondition {
                field: "abstractNote".into(),
                operator: "contains".into(),
                value: "transplant".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[0],
            &SavedSearchCondition {
                field: "extra".into(),
                operator: "contains".into(),
                value: "smith2024deep".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[1],
            &SavedSearchCondition {
                field: "year".into(),
                operator: "lessThan".into(),
                value: "2020".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[1],
            &SavedSearchCondition {
                field: "publicationTitle".into(),
                operator: "doesNotContain".into(),
                value: "Nature".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[1],
            &SavedSearchCondition {
                field: "itemType".into(),
                operator: "isNot".into(),
                value: "journalArticle".into(),
            }
        ));
    }

    #[test]
    fn persisted_prefs_deserializes_legacy_json_without_new_fields() {
        let legacy = json!({
            "theme_mode": "dark",
            "color_scheme": "paper",
            "custom_accent": "#2f6fdc",
            "font_choice": "inter",
            "base_font_size": 13.0,
            "view_mode": "cards",
            "group_by": "year",
            "sort_levels": [{ "key": "year", "dir": "desc" }],
            "qmode": "titleCreatorYear",
            "left_open": true,
            "right_open": true,
            "sidebar_width": 244.0,
            "itempane_width": 390.0,
            "cite_engine": "citeproc",
            "cite_style": "apa",
            "card_density": "comfortable",
            "show_unread_dots": true
        });
        let prefs: PersistedPrefs = serde_json::from_value(legacy).unwrap();
        assert_eq!(prefs.card_tile_mode, CardTileMode::PdfOrSite);
        assert!(prefs.card_fetch_site_icons);
        assert!(prefs.show_card_action_primary);
        assert!(prefs.show_card_action_webpage);
        assert!(prefs.show_card_action_cite);
        assert!(!prefs.show_card_action_quick_copy);
        assert!(!prefs.show_card_abstract);
        assert!(prefs.show_card_venue);
        assert!(!prefs.show_card_doi);
        assert!(!prefs.show_card_citekey);
        assert!(prefs.show_card_actions);
        assert!(prefs.show_card_tags);
        assert!(prefs.show_card_star);
        assert!(prefs.show_card_icons);
        assert_eq!(prefs.visible_columns, default_visible_columns());
        assert_eq!(prefs.column_widths.get("title"), Some(&360.0));
        // Files saved before shortcuts could be changed still load, with every default in force.
        assert!(prefs.shortcut_overrides.is_empty());
        assert!(!ShortcutRegistry::from_overrides(&prefs.shortcut_overrides).any_customised());
        // Files saved before the paper-article URL setting existed load with it off, as in Zotero.
        assert!(!prefs.cite_paper_article_urls);
        // Files saved before appearance customization fields existed load with defaults.
        assert_eq!(prefs.title_font, TitleFontChoice::Manrope);
        assert_eq!(prefs.card_surface, CardSurfaceStyle::Quiet);
        assert_eq!(prefs.section_header, SectionHeaderStyle::Neutral);
    }

    #[test]
    fn appearance_customization_prefs_round_trip_and_deserialize_backward_compat() {
        let legacy = json!({
            "theme_mode": "light",
            "color_scheme": "paper",
            "custom_accent": "#2f6fdc",
            "font_choice": "inter",
            "base_font_size": 13.0,
            "view_mode": "cards",
            "group_by": "year",
            "sort_levels": [{ "key": "year", "dir": "desc" }],
            "qmode": "titleCreatorYear",
            "left_open": true,
            "right_open": true,
            "sidebar_width": 244.0,
            "itempane_width": 390.0,
            "cite_engine": "citeproc-rs",
            "cite_style": "apa",
            "card_density": "comfortable",
            "show_unread_dots": true
        });
        let parsed: PersistedPrefs = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.title_font, TitleFontChoice::Manrope);
        assert_eq!(parsed.card_surface, CardSurfaceStyle::Quiet);
        assert_eq!(parsed.section_header, SectionHeaderStyle::Neutral);

        for (title_font, title_name) in [
            (TitleFontChoice::Manrope, "manrope"),
            (TitleFontChoice::MatchUi, "match_ui"),
            (TitleFontChoice::SourceSerif4, "source_serif4"),
            (TitleFontChoice::Inter, "inter"),
            (TitleFontChoice::Plex, "plex"),
        ] {
            for (card_surface, card_name) in [
                (CardSurfaceStyle::Quiet, "quiet"),
                (CardSurfaceStyle::Outlined, "outlined"),
                (CardSurfaceStyle::Elevated, "elevated"),
            ] {
                for (section_header, header_name) in [
                    (SectionHeaderStyle::Neutral, "neutral"),
                    (SectionHeaderStyle::Tinted, "tinted"),
                ] {
                    let prefs = PersistedPrefs {
                        title_font,
                        card_surface,
                        section_header,
                        ..PersistedPrefs::default()
                    };
                    let val = serde_json::to_value(&prefs).unwrap();
                    assert_eq!(val["title_font"], title_name);
                    assert_eq!(val["card_surface"], card_name);
                    assert_eq!(val["section_header"], header_name);
                    let back: PersistedPrefs = serde_json::from_value(val).unwrap();
                    assert_eq!(back.title_font, title_font);
                    assert_eq!(back.card_surface, card_surface);
                    assert_eq!(back.section_header, section_header);
                }
            }
        }
    }

    #[test]
    fn card_preview_and_actions_survive_a_save_and_load() {
        for (mode, name) in [
            (CardTileMode::Off, "off"),
            (CardTileMode::PdfOnly, "pdf_only"),
            (CardTileMode::PdfOrSite, "pdf_or_site"),
        ] {
            let prefs = PersistedPrefs {
                card_tile_mode: mode,
                card_fetch_site_icons: true,
                show_card_action_primary: false,
                show_card_action_webpage: false,
                show_card_action_cite: false,
                show_card_action_quick_copy: true,
                ..PersistedPrefs::default()
            };
            let json = serde_json::to_value(prefs).unwrap();
            assert_eq!(json["card_tile_mode"], name);
            let back: PersistedPrefs = serde_json::from_value(json).unwrap();
            assert_eq!(back.card_tile_mode, mode);
            assert!(back.card_fetch_site_icons);
            assert!(!back.show_card_action_primary);
            assert!(!back.show_card_action_webpage);
            assert!(!back.show_card_action_cite);
            assert!(back.show_card_action_quick_copy);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn card_view_config_preserves_hidden_choices_until_reset() {
        let mut st = AppState::open(None, true).expect("demo state");
        st.card_density = CardDensity::Compact;
        st.card_tile_mode = CardTileMode::Off;
        st.card_fetch_site_icons = false;
        st.show_card_abstract = true;
        st.show_card_tags = false;
        st.show_list_checkboxes = false;
        st.show_card_star = false;
        st.show_card_venue = false;
        st.show_card_doi = true;
        st.show_card_citekey = true;
        st.show_card_icons = false;
        st.show_card_actions = false;
        st.show_unread_dots = false;
        st.show_card_action_primary = false;
        st.show_card_action_webpage = false;
        st.show_card_action_cite = false;
        st.show_card_action_quick_copy = true;
        let custom = st.card_view_config();
        assert_eq!(custom.density, CardDensity::Compact);
        assert_eq!(custom.tile, CardTileMode::Off);
        assert!(!custom.fetch_site_icons && custom.show_abstract);
        assert!(!custom.show_tags && !custom.show_checkbox && !custom.show_star);
        assert!(custom.show_doi && custom.show_citekey && !custom.show_venue);
        assert!(!custom.show_icons && !custom.show_actions && !custom.show_unread);
        assert!(!custom.actions.primary && !custom.actions.webpage && !custom.actions.cite);
        assert!(custom.actions.quick_copy);

        st.restore_card_defaults();
        let reset = st.card_view_config();
        assert_eq!(reset.density, CardDensity::Comfortable);
        assert_eq!(reset.tile, CardTileMode::PdfOrSite);
        assert!(reset.fetch_site_icons && !reset.show_abstract);
        assert!(reset.show_tags && reset.show_checkbox && reset.show_star);
        assert!(!reset.show_doi && !reset.show_citekey && reset.show_venue);
        assert!(reset.show_icons && reset.show_actions && reset.show_unread);
        assert!(reset.actions.primary && reset.actions.webpage && reset.actions.cite);
        assert!(!reset.actions.quick_copy);
    }

    #[test]
    fn paper_article_url_setting_survives_a_save_and_load() {
        assert!(!PersistedPrefs::default().cite_paper_article_urls);
        let prefs = PersistedPrefs {
            cite_paper_article_urls: true,
            ..PersistedPrefs::default()
        };
        let text = serde_json::to_string_pretty(&prefs).unwrap();
        assert!(text.contains("\"cite_paper_article_urls\": true"), "{text}");
        let back: PersistedPrefs = serde_json::from_str(&text).unwrap();
        assert!(back.cite_paper_article_urls);
    }

    #[test]
    fn changed_shortcuts_survive_a_save_and_load() {
        let mut reg = ShortcutRegistry::new();
        reg.assign("app.settings", &Chord::parse("ctrl-alt-j").unwrap(), false)
            .unwrap();
        let prefs = PersistedPrefs {
            shortcut_overrides: reg.overrides().clone(),
            ..PersistedPrefs::default()
        };
        let text = serde_json::to_string_pretty(&prefs).unwrap();
        assert!(text.contains("\"shortcut_overrides\""));
        let back: PersistedPrefs = serde_json::from_str(&text).unwrap();
        let loaded = ShortcutRegistry::from_overrides(&back.shortcut_overrides);
        assert_eq!(loaded, reg);
        assert_eq!(loaded.display_for("app.settings", false), "Ctrl+Alt+J");
        assert_eq!(loaded.display_for("app.quit", false), "Ctrl+Q");
    }

    #[test]
    fn serialize_plugin_ui_tree_preserves_schema_and_adds_itempane_hints() {
        use zn_wasm_runtime::{PluginUiNode, PluginUiTree};

        let tree = PluginUiTree {
            plugin_id: "sample@zinc.test".into(),
            surface: "item-pane-section".into(),
            title: "Sample Section".into(),
            root: PluginUiNode::Stack {
                horizontal: true,
                gap: 8.0,
                children: vec![
                    PluginUiNode::Text {
                        content: "Hello".into(),
                        muted: false,
                        bold: true,
                    },
                    PluginUiNode::Button {
                        id: "refresh".into(),
                        label: "Refresh".into(),
                        primary: true,
                    },
                ],
            },
        };
        let raw = serialize_plugin_ui_tree(&tree);
        let parsed_val: Value = serde_json::from_str(&raw).expect("valid JSON");
        assert_eq!(parsed_val["root"]["direction"], "row");
        assert_eq!(parsed_val["root"]["children"][1]["look"], "primary");

        let roundtrip: PluginUiTree =
            serde_json::from_str(&raw).expect("roundtrips to PluginUiTree");
        assert_eq!(roundtrip, tree);
    }

    #[test]
    fn prefs_path_resolves_zotero_next_gpui_directory() {
        if let Some(p) = prefs_path() {
            assert_eq!(p.file_name().and_then(|n| n.to_str()), Some("prefs.json"));
            assert_eq!(
                p.parent()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str()),
                Some("zotero-next-gpui")
            );
        }
    }

    #[test]
    fn cite_engine_labels_are_plain_language() {
        assert_eq!(CiteEngine::Citeproc.label(), "Zotero's formatter");
        assert_eq!(CiteEngine::Hayagriva.label(), "Quick preview");
        assert_eq!(CiteEngine::CiteprocRs.label(), "Recommended");
        // The Rust formatter is the default for new installs and for saved settings without a choice.
        assert_eq!(CiteEngine::default(), CiteEngine::CiteprocRs);
        assert_eq!(
            PersistedPrefs::default().cite_engine,
            CiteEngine::CiteprocRs
        );
        let ser = serde_json::to_string(&CiteEngine::CiteprocRs).unwrap();
        assert_eq!(ser, "\"citeproc-rs\"");
        let de: CiteEngine = serde_json::from_str(&ser).unwrap();
        assert_eq!(de, CiteEngine::CiteprocRs);
    }

    #[test]
    fn read_state_atomic_persistence_roundtrips() {
        let dir = std::env::temp_dir().join(format!("zinc-read-state-test-{}", std::process::id()));
        let path = dir.join("read-state.json");
        let _ = std::fs::remove_dir_all(&dir);

        let mut keys = HashSet::new();
        keys.insert("ITEM0002".to_owned());
        keys.insert("ITEM0001".to_owned());
        save_read_keys_atomic(&path, &keys).expect("atomic save succeeds");

        let loaded = load_read_keys_from(&path);
        assert_eq!(loaded, keys);

        keys.remove("ITEM0001");
        save_read_keys_atomic(&path, &keys).expect("atomic overwrite succeeds");
        let loaded2 = load_read_keys_from(&path);
        assert_eq!(loaded2, keys);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reveal_item_clears_conflicting_filters_and_selects_item() {
        let mut st = AppState::open(None, true).expect("demo state");
        let target = st.items.last().expect("demo has items").key.clone();

        // Apply conflicting search + tag filter so target is filtered out
        st.filter_query = "definitely-no-match-xyz".into();
        st.tag_filter = vec!["nonexistent-tag".into()];
        st.view = LibraryView::Unfiled;
        st.reload_items_sync();
        assert!(st.items.is_empty());

        assert!(st.reveal_item_sync(&target));
        assert!(st.filter_query.is_empty());
        assert!(st.tag_filter.is_empty());
        assert_eq!(st.view, LibraryView::MyLibrary);
        assert_eq!(st.primary_selected.as_deref(), Some(target.as_str()));
        assert_eq!(st.selected_keys, vec![target]);
    }

    #[test]
    fn reveal_item_expands_collapsed_groups_and_requests_one_scroll() {
        let mut st = AppState::open(None, true).expect("demo state");
        let target = st.items.last().expect("demo has items").key.clone();
        st.collapsed_groups.insert("2024".to_owned());

        assert!(st.reveal_item_sync(&target));
        assert!(st.collapsed_groups.is_empty());
        assert!(st.has_pending_scroll_to_item());
        assert_eq!(
            st.take_pending_scroll_to_item().as_deref(),
            Some(target.as_str())
        );
        assert_eq!(st.take_pending_scroll_to_item(), None);

        assert!(!st.reveal_item_sync("NOPE0000"));
        assert_eq!(st.take_pending_scroll_to_item(), None);
    }

    #[test]
    fn items_revision_tracks_list_rows_only() {
        let mut st = AppState::open(None, true).expect("demo state");
        let start = st.items_revision;
        let rows = st.list_rows_revision();

        // Selection, detail loads and toasts leave the list rows alone.
        let key = st.items[0].key.clone();
        st.selected_keys = vec![key.clone()];
        st.primary_selected = Some(key);
        st.load_selected_detail_sync();
        st.push_toast(9_999, "Saved".to_owned(), None, ToastKind::Info);
        assert_eq!(st.items_revision, start);
        assert_eq!(st.list_rows_revision(), rows);

        st.reload_items_sync();
        let reloaded = st.items_revision;
        assert!(reloaded > start, "a reload changes the rows");
        assert!(st.list_rows_revision() > rows);

        st.sort_levels = vec![SortLevel {
            key: "title".to_owned(),
            dir: SortDir::Desc,
        }];
        st.reload_items_sync();
        let sorted = st.items_revision;
        assert!(sorted > reloaded, "a new sort order changes the rows");

        st.group_by = GroupBy::ItemType;
        st.reload_items_sync();
        assert!(
            st.items_revision > sorted,
            "a new grouping changes the rows"
        );

        let grouped = st.items_revision;
        let target = st.items.last().expect("demo has items").key.clone();
        st.collapsed_groups.insert("book".to_owned());
        assert!(st.reveal_item_sync(&target));
        assert!(
            st.items_revision > grouped,
            "expanding collapsed groups changes the rows"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn insert_test_attachment(
        db: &dyn SqlBackend,
        key: &str,
        link_mode: &str,
        path: &str,
        url: &str,
    ) {
        let null_or = |v: &str| {
            if v.is_empty() {
                "NULL".to_owned()
            } else {
                format!("'{v}'")
            }
        };
        db.execute(
            &format!(
                "INSERT INTO items (key, item_type, title, data, date_added, date_modified)
                 VALUES ('{key}', 'attachment', 'Paper', json_object('itemType', 'attachment'),
                         '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')"
            ),
            &[],
        )
        .unwrap();
        db.execute(
            &format!(
                "INSERT INTO attachments (item_key, link_mode, content_type, path, url)
                 VALUES ('{key}', '{link_mode}', 'application/pdf', {}, {})",
                null_or(path),
                null_or(url)
            ),
            &[],
        )
        .unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn undo_and_redo_of_a_new_annotation_reach_the_library(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            insert_test_attachment(st.db(), "ANNOTPDF", "imported_file", "", "");
            let row = json!({
                "id": "ANN00001",
                "type": "highlight",
                "sortIndex": "00000|000000|00000",
                "position": { "pageIndex": 0 },
                "dateModified": "2024-01-01T00:00:00Z",
            });
            st.save_reader_annotations("ANNOTPDF", std::slice::from_ref(&row), &[])
                .expect("save");
            st.record_reader_annotation_undo(
                "Add Highlight".into(),
                "ANNOTPDF".into(),
                None,
                Some(row.clone()),
                cx,
            );
            let added = st.annotations_revision;

            assert!(st.undo(cx));
            assert!(st.reader_annotations("ANNOTPDF").expect("read").is_empty());
            let undone = st.annotations_revision;
            assert_ne!(undone, added);

            assert!(st.redo(cx));
            assert_eq!(st.reader_annotations("ANNOTPDF").expect("read"), [row]);
            assert_ne!(st.annotations_revision, undone);
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn resolve_attachment_path_finds_local_file_without_url() {
        let st = AppState::open(None, true).expect("demo state");
        insert_test_attachment(st.db(), "LOCALPDF", "linked_file", "/papers/local.pdf", "");
        insert_test_attachment(
            st.db(),
            "WEBLINK1",
            "linked_url",
            "",
            "https://example.org/a",
        );

        assert_eq!(
            st.resolve_attachment_path("LOCALPDF").as_deref(),
            Some("/papers/local.pdf")
        );
        assert_eq!(
            st.resolve_attachment_path_and_url("LOCALPDF").0.as_deref(),
            Some("/papers/local.pdf"),
            "agrees with the path-and-address lookup"
        );
        assert_eq!(st.resolve_attachment_path("WEBLINK1"), None);
        assert_eq!(st.resolve_attachment_path("MISSING1"), None);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn resolve_attachment_path_from_db_file_reads_library_file() {
        let dir = std::env::temp_dir().join(format!(
            "zinc-att-path-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("library.sqlite");
        let db_path = db_file.to_string_lossy().into_owned();
        {
            let db = RusqliteBackend::open_library(&db_path).unwrap();
            insert_test_attachment(&db, "LOCALPDF", "linked_file", "/papers/local.pdf", "");
            insert_test_attachment(
                &db,
                "RELPDF01",
                "linked_file",
                "attachments:sub/rel.pdf",
                "",
            );
        }

        assert_eq!(
            resolve_attachment_path_from_db_file(&db_path, None, "LOCALPDF").as_deref(),
            Some("/papers/local.pdf")
        );
        assert_eq!(
            resolve_attachment_path_from_db_file(&db_path, Some("/base"), "RELPDF01").as_deref(),
            Some("/base/sub/rel.pdf")
        );
        assert_eq!(
            resolve_attachment_path_from_db_file(&db_path, None, "MISSING1"),
            None
        );

        READONLY_ATTACHMENT_DB.with(|slot| {
            *slot.borrow_mut() = None;
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn resolve_hinted_attachment_path_equivalence_and_zero_sqlite_proof() {
        use zn_base::traits::SqlValue;

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zinc-hinted-att-proof-{}-{nonce}",
            std::process::id()
        ));
        let dir2 = std::env::temp_dir().join(format!(
            "zinc-hinted-att-proof-alt-{}-{nonce}",
            std::process::id()
        ));
        let absent_dir = std::env::temp_dir().join(format!(
            "zinc-hinted-att-proof-absent-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("storage").join("STORPDF2")).unwrap();
        std::fs::create_dir_all(dir.join("storage").join("NONEFLB2")).unwrap();
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::create_dir_all(absent_dir.join("storage").join("STORPDF2")).unwrap();

        let storage_pdf = dir.join("storage").join("STORPDF2").join("paper.pdf");
        std::fs::write(&storage_pdf, b"%PDF-1.4\n").unwrap();
        let storage_pdf_str = storage_pdf.to_string_lossy().into_owned();

        let fallback_pdf = dir.join("storage").join("NONEFLB2").join("fallback.pdf");
        std::fs::write(&fallback_pdf, b"%PDF-1.4\n").unwrap();
        let fallback_pdf_str = fallback_pdf.to_string_lossy().into_owned();

        let absent_storage_pdf = absent_dir.join("storage").join("STORPDF2").join("paper.pdf");
        std::fs::write(&absent_storage_pdf, b"%PDF-1.4\n").unwrap();
        let absent_storage_str = absent_storage_pdf.to_string_lossy().into_owned();

        let db_file = dir.join("library.sqlite");
        let db_path = db_file.to_string_lossy().into_owned();
        let db2_file = dir2.join("library.sqlite");
        let db2_path = db2_file.to_string_lossy().into_owned();
        let absent_db_path = absent_dir
            .join("missing.sqlite")
            .to_string_lossy()
            .into_owned();

        let insert_parent_and_att = |db: &dyn SqlBackend,
                                     parent_key: &str,
                                     att_key: &str,
                                     link_mode: &str,
                                     raw_path: Option<&str>| {
            db.execute(
                "INSERT INTO items (key, item_type, title, data, date_added, date_modified)
                 VALUES (?, 'journalArticle', ?, json_object('itemType', 'journalArticle', 'title', ?),
                         '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
                &[
                    SqlValue::Text(parent_key.to_owned()),
                    SqlValue::Text(parent_key.to_owned()),
                    SqlValue::Text(parent_key.to_owned()),
                ],
            )
            .unwrap();
            db.execute(
                "INSERT INTO items (key, item_type, parent_key, title, data, date_added, date_modified)
                 VALUES (?, 'attachment', ?, 'Paper', json_object('itemType', 'attachment'),
                         '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z')",
                &[
                    SqlValue::Text(att_key.to_owned()),
                    SqlValue::Text(parent_key.to_owned()),
                ],
            )
            .unwrap();
            let path_val = raw_path
                .map(|p| SqlValue::Text(p.to_owned()))
                .unwrap_or(SqlValue::Null);
            db.execute(
                "INSERT INTO attachments (item_key, link_mode, content_type, path, url)
                 VALUES (?, ?, 'application/pdf', ?, NULL)",
                &[
                    SqlValue::Text(att_key.to_owned()),
                    SqlValue::Text(link_mode.to_owned()),
                    path_val,
                ],
            )
            .unwrap();
        };

        let listed_items = {
            let db = RusqliteBackend::open_library(&db_path).unwrap();
            insert_parent_and_att(&db, "PARLOC22", "LOCALPDF", "linked_file", Some("/papers/local.pdf"));
            insert_parent_and_att(&db, "PARREL22", "RELPDF22", "linked_file", Some("attachments:sub/rel.pdf"));
            insert_parent_and_att(&db, "PARESC22", "ESCPDF22", "linked_file", Some("attachments:../escape.pdf"));
            insert_parent_and_att(&db, "PARSTR22", "STORPDF2", "imported_file", Some("storage:paper.pdf"));
            insert_parent_and_att(&db, "PARFLB22", "NONEFLB2", "imported_file", None);
            insert_parent_and_att(&db, "PARDBO22", "DBONLY22", "linked_file", Some("/papers/db_only.pdf"));
            list_items(&db, &ListOptions::default()).unwrap().items
        };
        assert_eq!(listed_items.len(), 6);
        {
            let db2 = RusqliteBackend::open_library(&db2_path).unwrap();
            insert_test_attachment(&db2, "OTHERPDF", "linked_file", "/papers/other.pdf", "");
        }

        // 1. Equivalence across every PrimaryAttachment produced by `summarize` (both with and without base_dir).
        for base_dir in [None, Some("/base")] {
            for item in &listed_items {
                let pa = item
                    .primary_attachment
                    .as_ref()
                    .expect("fixture item has primary attachment");
                let via_db = resolve_attachment_path_from_db_file(&db_path, base_dir, &pa.key);
                let via_hint = resolve_hinted_attachment_path(
                    &db_path,
                    base_dir,
                    &pa.key,
                    pa.path.as_deref(),
                );
                assert_eq!(
                    via_hint, via_db,
                    "hinted resolution must equal DB resolution for {} (base_dir={base_dir:?})",
                    pa.key
                );
            }
        }

        // 2. Explicit mode-by-mode equivalence and exact expected values.
        let cases: [(&str, Option<&str>, Option<&str>, Option<&str>); 9] = [
            ("LOCALPDF", None, Some("/papers/local.pdf"), Some("/papers/local.pdf")),
            ("LOCALPDF", Some("/base"), Some("/papers/local.pdf"), Some("/papers/local.pdf")),
            ("RELPDF22", Some("/base"), Some("attachments:sub/rel.pdf"), Some("/base/sub/rel.pdf")),
            ("RELPDF22", None, Some("attachments:sub/rel.pdf"), None),
            ("ESCPDF22", Some("/base"), Some("attachments:../escape.pdf"), None),
            ("STORPDF2", None, Some("storage:paper.pdf"), Some(storage_pdf_str.as_str())),
            ("NONEFLB2", None, None, Some(fallback_pdf_str.as_str())),
            ("DBONLY22", None, None, Some("/papers/db_only.pdf")),
            ("MISSING1", None, None, None),
        ];
        for (att_key, base_dir, hint, expected) in cases {
            let via_db = resolve_attachment_path_from_db_file(&db_path, base_dir, att_key);
            let via_hint = resolve_hinted_attachment_path(&db_path, base_dir, att_key, hint);
            assert_eq!(
                via_hint, via_db,
                "hinted vs DB mismatch for {att_key} (base_dir={base_dir:?}, hint={hint:?})"
            );
            assert_eq!(
                via_hint.as_deref(),
                expected,
                "unexpected resolved path for {att_key} (base_dir={base_dir:?}, hint={hint:?})"
            );
        }

        // 3. `:memory:` and empty-path guards never attempt to open a DB file.
        assert_eq!(resolve_attachment_path_from_db_file(":memory:", None, "LOCALPDF"), None);
        assert_eq!(resolve_attachment_path_from_db_file("", None, "LOCALPDF"), None);
        assert_eq!(resolve_hinted_attachment_path(":memory:", None, "LOCALPDF", None), None);
        assert_eq!(resolve_hinted_attachment_path("", None, "LOCALPDF", None), None);
        assert_eq!(
            resolve_hinted_attachment_path(":memory:", None, "STORPDF2", Some("storage:paper.pdf")),
            None
        );
        assert_eq!(
            resolve_hinted_attachment_path(":memory:", None, "LOCALPDF", Some("/papers/local.pdf"))
                .as_deref(),
            Some("/papers/local.pdf")
        );

        // 4. Zero-SQLite proof: when the SQLite file is absent/unreachable, DB lookup returns None
        //    but hinted resolution still succeeds for literal, attachments:<rel>, and storage:<filename>.
        assert_eq!(
            resolve_attachment_path_from_db_file(&absent_db_path, Some("/base"), "LOCALPDF"),
            None
        );
        assert_eq!(
            resolve_attachment_path_from_db_file(&absent_db_path, Some("/base"), "STORPDF2"),
            None
        );
        assert_eq!(
            resolve_hinted_attachment_path(
                &absent_db_path,
                None,
                "LOCALPDF",
                Some("/papers/local.pdf")
            )
            .as_deref(),
            Some("/papers/local.pdf")
        );
        assert_eq!(
            resolve_hinted_attachment_path(
                &absent_db_path,
                Some("/base"),
                "RELPDF22",
                Some("attachments:sub/rel.pdf")
            )
            .as_deref(),
            Some("/base/sub/rel.pdf")
        );
        assert_eq!(
            resolve_hinted_attachment_path(
                &absent_db_path,
                None,
                "RELPDF22",
                Some("attachments:sub/rel.pdf")
            ),
            None
        );
        assert_eq!(
            resolve_hinted_attachment_path(
                &absent_db_path,
                Some("/base"),
                "ESCPDF22",
                Some("attachments:../escape.pdf")
            ),
            None
        );
        assert_eq!(
            resolve_hinted_attachment_path(
                &absent_db_path,
                None,
                "STORPDF2",
                Some("storage:paper.pdf")
            )
            .as_deref(),
            Some(absent_storage_str.as_str())
        );

        // 5. Thread-local cached connection switches cleanly between distinct DB files.
        assert_eq!(
            resolve_attachment_path_from_db_file(&db2_path, None, "OTHERPDF").as_deref(),
            Some("/papers/other.pdf")
        );
        assert_eq!(
            resolve_attachment_path_from_db_file(&db_path, None, "LOCALPDF").as_deref(),
            Some("/papers/local.pdf")
        );

        READONLY_ATTACHMENT_DB.with(|slot| {
            *slot.borrow_mut() = None;
        });
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
        let _ = std::fs::remove_dir_all(&absent_dir);
    }

    #[test]
    fn deferred_reveal_replays_once_items_load() {
        let mut st = AppState::open(None, true).expect("demo state");
        let target = st.items.last().expect("demo has items").key.clone();

        // The list has not loaded yet: the reveal fails and is kept.
        st.items.clear();
        assert!(!st.reveal_item_sync(&target));
        st.queue_reveal_when_loaded(target.clone(), Some("primary".to_owned()));
        assert_eq!(st.replay_pending_reveal_sync(), None);
        assert!(
            st.has_pending_reveal_after_load(),
            "an empty list keeps the reveal"
        );

        // The items arrive: the reveal runs once, with its attachment request.
        st.reload_items_sync();
        assert_eq!(
            st.replay_pending_reveal_sync(),
            Some((target.clone(), Some("primary".to_owned())))
        );
        assert_eq!(st.primary_selected.as_deref(), Some(target.as_str()));
        assert_eq!(
            st.take_pending_scroll_to_item().as_deref(),
            Some(target.as_str())
        );
        assert!(!st.has_pending_reveal_after_load());
        assert_eq!(st.replay_pending_reveal_sync(), None);

        // A loaded list without the item drops the request instead of keeping it forever.
        st.queue_reveal_when_loaded("NOPE0000".to_owned(), None);
        assert_eq!(st.replay_pending_reveal_sync(), None);
        assert!(!st.has_pending_reveal_after_load());
    }

    #[test]
    fn readable_child_attachment_prefers_pdf_then_epub_then_page() {
        let child = |key: &str, item_type: &str, title: &str, ct: Option<&str>| ChildSummary {
            key: key.into(),
            item_type: item_type.into(),
            title: title.into(),
            content_type: ct.map(str::to_owned),
            link_mode: None,
            has_file: true,
            annotation_count: 0,
        };
        let children = vec![
            child("NOTE0001", "note", "paper.pdf", None),
            child("PAGE0001", "attachment", "Snapshot", Some("text/html")),
            child("BOOK0001", "attachment", "book.EPUB", None),
            child(
                "PDF00001",
                "attachment",
                "Full Text",
                Some("application/pdf"),
            ),
        ];
        assert_eq!(
            readable_child_attachment(&children).map(|c| c.key.as_str()),
            Some("PDF00001")
        );
        assert_eq!(
            readable_child_attachment(&children[..3]).map(|c| c.key.as_str()),
            Some("BOOK0001")
        );
        assert_eq!(
            readable_child_attachment(&children[..2]).map(|c| c.key.as_str()),
            Some("PAGE0001")
        );
        assert_eq!(readable_child_attachment(&children[..1]), None);
    }

    #[test]
    fn editing_active_saved_search_immediately_refreshes_items() {
        let mut st = AppState::open(None, true).expect("demo state");
        let first_title_word = st
            .items
            .first()
            .expect("demo has items")
            .title
            .split_whitespace()
            .find(|w| w.len() >= 4)
            .unwrap_or("Paper")
            .to_owned();

        let key = "MEM99001";
        st.view = LibraryView::SavedSearch(key.to_owned());
        st.apply_saved_search_update_sync(
            key,
            "No Match Yet",
            true,
            vec![SavedSearchCondition {
                field: "title".into(),
                operator: "contains".into(),
                value: "zzzz-impossible-token".into(),
            }],
        );
        assert!(st.items.is_empty());

        // Edit the active saved search to match a real title word -> items refresh immediately
        st.apply_saved_search_update_sync(
            key,
            "Updated Search",
            true,
            vec![SavedSearchCondition {
                field: "title".into(),
                operator: "contains".into(),
                value: first_title_word,
            }],
        );
        assert!(!st.items.is_empty());
    }

    fn create_test_item(db: &dyn SqlBackend, data: Value) -> String {
        let Value::Object(map) = data else {
            panic!("item data is an object");
        };
        let detail = create_item(db, &map, Some(USER_LIBRARY), CreateItemOptions::default())
            .expect("create item");
        detail.data["key"].as_str().expect("key").to_owned()
    }

    fn item_title(db: &dyn SqlBackend, key: &str) -> String {
        let detail = get_item_detail(db, key).expect("read").expect("item");
        detail.data["title"].as_str().expect("title").to_owned()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn edits_are_judged_by_the_items_own_library(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        use zn_db::db::libraries::LibraryType;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            let note = create_test_item(&*st.db, json!({"itemType": "note", "note": "<p>a</p>"}));
            let article = create_test_item(
                &*st.db,
                json!({"itemType": "journalArticle", "title": "Old"}),
            );
            st.libraries.push(Library {
                id: 42,
                library_type: LibraryType::Group,
                group_id: Some(9001),
                name: "Read-only Group".into(),
                editable: false,
                files_editable: false,
                removed: false,
            });
            // The user has switched to the group while edits of My Library are still pending.
            st.library_id = 42;
            st.patch_item_field(&article, "title", json!("New"), cx);
            st.patch_item_field(&article, "title", json!("Newer"), cx);
            assert_eq!(item_title(&*st.db, &article), "Newer");
            assert_eq!(st.save_note_html(&note, "<p>b</p>".into(), cx), Ok(()));
            let copy = st
                .save_note_copy(&note, "<p>c</p>".into(), cx)
                .expect("copy");
            assert_eq!(
                library_of_item(&*st.db, &copy).expect("library"),
                Some(USER_LIBRARY)
            );
            assert!(st.undo(cx));
            assert_eq!(item_title(&*st.db, &article), "New");

            st.library_read_only = true;
            st.library_read_only_reason = Some("Read-only tab.".into());
            assert!(st.is_active_library_readonly());
            assert_eq!(
                st.save_note_html(&note, "<p>d</p>".into(), cx),
                Err("Read-only tab.".to_owned())
            );
            assert!(!st.undo(cx));
            st.patch_item_field(&article, "title", json!("Refused"), cx);
            assert_eq!(item_title(&*st.db, &article), "New");
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn collection_export_and_delete_reach_past_the_first_thousand_items(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        let out = std::env::temp_dir().join(format!("zinc-bulk-{}.ris", std::process::id()));
        state.update(cx, |st, cx| {
            let collection = create_collection(
                &*st.db,
                "Bulk",
                None,
                Some(USER_LIBRARY),
                CreateCollectionOptions::default(),
            )
            .expect("collection");
            for i in 0..1001 {
                create_test_item(
                    &*st.db,
                    json!({
                        "itemType": "journalArticle",
                        "title": format!("Bulk {i}"),
                        "collections": [collection.key.clone()],
                    }),
                );
            }
            st.export_collection_key = Some(collection.key.clone());
            st.export_to_path(out.to_str().expect("path"), "ris", cx);
            assert_eq!(
                st.toasts.last().expect("toast").title,
                "Exported 1001 item(s)"
            );

            st.delete_collection_and_items(&collection.key, cx);
            assert_eq!(st.undo_label(), Some("Move 1001 item(s) to Trash"));
        });
        let _ = std::fs::remove_file(out);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn failed_trash_and_collection_writes_are_reported(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            let article = create_test_item(
                &*st.db,
                json!({"itemType": "journalArticle", "title": "Kept"}),
            );
            st.db.execute("PRAGMA query_only = 1", &[]).expect("pragma");
            st.set_items_deleted(std::slice::from_ref(&article), true, cx);
            let toast = st.toasts.last().expect("toast");
            assert_eq!(
                (toast.title.as_str(), toast.kind),
                ("Could not move to Trash", ToastKind::Error)
            );
            assert_eq!(st.undo_label(), None);

            let collection = st.collections[0].key.clone();
            st.rename_collection(&collection, "Renamed", cx);
            assert_eq!(
                st.toasts.last().expect("toast").title,
                "Could not rename collection"
            );
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn a_reload_that_lands_after_a_view_switch_keeps_the_new_view(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let dir = std::env::temp_dir().join(format!(
            "zinc-stale-reload-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("library.sqlite").to_string_lossy().into_owned();
        {
            let db = RusqliteBackend::open_library(&path).expect("library");
            create_test_item(&db, json!({"itemType": "book", "title": "Kept"}));
            let binned = create_test_item(&db, json!({"itemType": "book", "title": "Binned"}));
            db_set_items_deleted(&db, &[binned], true).expect("trash");
        }
        let state = cx.update(|cx| {
            cx.new(|_| {
                let mut st = AppState::open(None, true).expect("demo state");
                // A library file, so the reload runs on a second connection.
                st.db = Box::new(RusqliteBackend::open_library(&path).expect("open"));
                st.db_path = path.clone();
                st.is_demo = false;
                st.reload_all_sync();
                st
            })
        });
        state.update(cx, |st, cx| {
            st.reload_all_async(cx);
            st.set_view(LibraryView::Trash, cx);
        });
        cx.run_until_parked();
        state.update(cx, |st, _| {
            let titles: Vec<&str> = st.items.iter().map(|i| i.title.as_str()).collect();
            assert_eq!(titles, ["Binned"]);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn a_running_plugin_does_not_hold_up_reader_tabs_or_the_plugin_list(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            let host = Arc::clone(&st.plugin_host);
            let (held_tx, held_rx) = std::sync::mpsc::channel();
            let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
            let plugin_call = std::thread::spawn(move || {
                let _host = host.lock().expect("plugin host");
                held_tx.send(()).expect("test is waiting");
                // Whether the UI calls returned while the host was still busy.
                done_rx.recv_timeout(Duration::from_secs(5)).is_ok()
            });
            held_rx.recv().expect("host held");
            st.active_tab = ActiveTab::Reader("ATTACH01".into());
            st.close_reader_tab("ATTACH01", cx);
            st.sync_plugins_ui();
            let _ = done_tx.send(());
            assert!(
                plugin_call.join().expect("thread"),
                "the UI thread waited for the plugin"
            );
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn import_from_clipboard_reads_reference_text(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(
                "@article{doe, title={Clipboard Paper}, author={Doe, Jane}, year={2024}}".into(),
            ));
            // Importing must not go looking for PDFs online.
            st.auto_attach_pdfs = false;
            st.import_from_clipboard(cx);
            assert!(
                st.items
                    .iter()
                    .any(|i| i.title.eq_ignore_ascii_case("Clipboard Paper"))
            );
            assert!(
                st.collections
                    .iter()
                    .any(|c| c.name.starts_with("Clipboard import "))
            );
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_unreadable_preferences_file_is_kept_aside() {
        let dir = std::env::temp_dir().join(format!(
            "zinc-bad-prefs-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("prefs.json");
        let written_by_a_newer_version = br#"{"theme_mode":"Chartreuse"}"#;
        std::fs::write(&path, written_by_a_newer_version).expect("write");

        let loaded = read_prefs_file(&path, true).expect("file is there");
        let kept = dir.join("prefs.json.bad");
        assert_eq!(loaded.problem, Some(PrefsProblem::MovedAside(kept.clone())));
        assert!(!path.exists());
        assert_eq!(
            std::fs::read(&kept).expect("kept"),
            written_by_a_newer_version
        );

        // A file that lacks most fields still loads.
        std::fs::write(&path, br#"{"show_menubar":true}"#).expect("write");
        let loaded = read_prefs_file(&path, true).expect("file is there");
        assert_eq!(loaded.problem, None);
        assert!(loaded.prefs.show_menubar);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn readonly_group_library_detection() {
        use zn_db::db::libraries::LibraryType;

        let mut st = AppState::open(None, true).expect("demo state");
        assert!(!st.is_active_library_readonly());

        st.libraries.push(Library {
            id: 42,
            library_type: LibraryType::Group,
            group_id: Some(9001),
            name: "Read-only Group".into(),
            editable: false,
            files_editable: false,
            removed: false,
        });
        st.libraries.push(Library {
            id: 43,
            library_type: LibraryType::Group,
            group_id: Some(9002),
            name: "Writable Group".into(),
            editable: true,
            files_editable: true,
            removed: false,
        });

        st.library_id = 42;
        assert!(st.is_active_library_readonly());

        st.library_id = 43;
        assert!(!st.is_active_library_readonly());

        st.library_id = USER_LIBRARY;
        assert!(!st.is_active_library_readonly());
    }

    #[test]
    fn open_defers_duplicate_scan_until_explicitly_refreshed() {
        let mut st = AppState::open(None, true).expect("demo state");
        assert!(
            !st.duplicates_loaded,
            "AppState::open should defer duplicate detection off the startup path"
        );
        st.refresh_duplicates();
        assert!(st.duplicates_loaded);
        assert_eq!(st.duplicate_count, st.duplicate_groups.len() as i64);
    }

    #[test]
    fn open_fast_loads_first_paint_immediately_and_hydrates_in_background() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "zinc-open-fast-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let db_file = tmp_dir.join("library.sqlite");
        {
            let db = RusqliteBackend::open_library(db_file.to_str().unwrap()).unwrap();
            seed_demo_library(&db, None);
        }

        let mut st =
            AppState::open_fast(Some(db_file.to_string_lossy().into_owned()), false).unwrap();
        // First paint has real items + collections immediately, without loading tags or duplicates.
        assert!(
            !st.items.is_empty(),
            "first paint should have visible items"
        );
        assert!(
            !st.collections.is_empty(),
            "first paint should have collections"
        );
        assert!(
            !st.tags_section_open,
            "tags section starts collapsed on fast boot"
        );
        assert!(
            st.tags.is_empty() && !st.tags_loaded,
            "tags must not load at startup"
        );
        assert!(!st.duplicates_loaded, "duplicates must not load at startup");

        // Wait up to 3s for background items/groups + services hydration to finish
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            let _ = st.drain_bg_services();
            let _ = st.drain_bg_hydration();
            if st.bg_hydrate_rx.is_none() && st.bg_services_rx.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            st.bg_hydrate_rx.is_none(),
            "background items hydration should finish"
        );
        assert!(
            st.bg_services_rx.is_none(),
            "background services should finish"
        );
        // Confirm tags and duplicates STILL did not run automatically at startup!
        assert!(
            st.tags.is_empty() && !st.tags_loaded,
            "tags remain unloaded until opened"
        );
        assert!(
            !st.duplicates_loaded,
            "duplicates remain unloaded until opened"
        );

        // Opening Tags loads tags on demand off-thread
        st.tags_section_open = true;
        st.ensure_tags_loaded_async();
        let tag_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < tag_deadline {
            let _ = st.drain_bg_tags();
            if st.tags_loaded {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            st.tags_loaded && !st.tags.is_empty(),
            "tags load on demand when opened"
        );

        // Opening Duplicates loads duplicates on demand
        st.ensure_duplicates_loaded();
        assert!(
            st.duplicates_loaded,
            "duplicates load on demand when opened"
        );

        drop(st);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_with_backend_seeds_and_exposes_trait_object_db() {
        let backend: Box<dyn SqlBackend> =
            Box::new(RusqliteBackend::open_library(":memory:").expect("memory sqlite"));
        let st = AppState::open_with_backend(backend, ":memory:".into(), true, true)
            .expect("open_with_backend succeeds");
        assert!(st.is_demo);
        assert!(!st.items.is_empty(), "seeded demo items loaded");
        assert!(!st.collections.is_empty(), "seeded demo collections loaded");
        let db_ref: &dyn SqlBackend = st.db();
        let detail = get_item_detail(db_ref, &st.items[0].key).expect("query via &dyn SqlBackend");
        assert!(detail.is_some());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn auto_download_zotero_translators_defaults_false_and_persists_across_reload() {
        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        assert!(
            !PersistedPrefs::default().auto_download_zotero_translators,
            "auto_download_zotero_translators must default to false (strict opt-in)"
        );
        assert!(!WebExtractorsStatus::default().auto_download_zotero_translators);

        let tmp_cfg = std::env::temp_dir().join(format!(
            "zinc-auto-dl-prefs-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp_cfg).expect("create isolated config dir");

        #[cfg(target_os = "windows")]
        let env_key = "APPDATA";
        #[cfg(target_os = "macos")]
        let env_key = "HOME";
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        let env_key = "XDG_CONFIG_HOME";

        struct EnvRestore {
            key: &'static str,
            prev: Option<std::ffi::OsString>,
            tmp_dir: PathBuf,
        }
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                // SAFETY: serialized by `ENV_LOCK` for the duration of this test.
                unsafe {
                    if let Some(ref v) = self.prev {
                        std::env::set_var(self.key, v);
                    } else {
                        std::env::remove_var(self.key);
                    }
                }
                let _ = std::fs::remove_dir_all(&self.tmp_dir);
            }
        }

        let prev = std::env::var_os(env_key);
        let _restore = EnvRestore {
            key: env_key,
            prev,
            tmp_dir: tmp_cfg.clone(),
        };
        // SAFETY: serialized by `ENV_LOCK` for the duration of this test.
        unsafe {
            std::env::set_var(env_key, &tmp_cfg);
        }

        // 1. Fresh AppState starts with auto_download_zotero_translators == false.
        let db_path = tmp_cfg.join("library.sqlite").to_string_lossy().into_owned();
        let mut st = AppState::open(Some(db_path.clone()), false).expect("open fresh state");
        assert!(!st.auto_download_zotero_translators);
        assert!(!st.web_extractors_status().auto_download_zotero_translators);
        assert!(!st.services.translator_status().auto_download_enabled);

        // 2. Enabling & persisting via save_prefs_now survives a fresh AppState reload.
        st.auto_download_zotero_translators = true;
        st.save_prefs_now();
        st.sync_translator_status_bridge();
        assert!(st.services.translator_status().auto_download_enabled);
        drop(st);

        let mut reloaded =
            AppState::open(Some(db_path.clone()), false).expect("reload state with opt-in enabled");
        assert!(
            reloaded.auto_download_zotero_translators,
            "auto_download_zotero_translators=true must persist across AppState reload"
        );
        assert!(reloaded.web_extractors_status().auto_download_zotero_translators);
        assert!(reloaded.services.translator_status().auto_download_enabled);

        // 3. Disabling & persisting survives reload back to false.
        reloaded.auto_download_zotero_translators = false;
        reloaded.save_prefs_now();
        drop(reloaded);

        let reloaded_off =
            AppState::open(Some(db_path), false).expect("reload state with opt-in disabled");
        assert!(
            !reloaded_off.auto_download_zotero_translators,
            "auto_download_zotero_translators=false must persist across AppState reload"
        );
    }

    #[test]
    fn full_theme_prefs_backward_compat_and_custom_theme_round_trip() {
        let legacy = json!({
            "theme_mode": "light",
            "color_scheme": "paper",
            "custom_accent": "#2f6fdc",
            "font_choice": "inter",
            "base_font_size": 13.0,
            "view_mode": "cards",
            "group_by": "year",
            "sort_levels": [{ "key": "year", "dir": "desc" }],
            "qmode": "titleCreatorYear",
            "left_open": true,
            "right_open": true,
            "sidebar_width": 244.0,
            "itempane_width": 390.0,
            "cite_engine": "citeproc-rs",
            "cite_style": "apa",
            "card_density": "comfortable",
            "show_unread_dots": true
        });
        let parsed: PersistedPrefs = serde_json::from_value(legacy).expect("legacy prefs");
        assert_eq!(parsed.base_palette, BasePalette::Paper);
        assert_eq!(parsed.contrast_level, ContrastLevel::Standard);
        assert_eq!(parsed.corner_style, CornerStyle::Rounded);
        assert_eq!(parsed.item_header_style, ItemHeaderStyle::Tinted);
        assert_eq!(parsed.journal_color_style, JournalColorStyle::Teal);
        assert_eq!(parsed.custom_journal, "#1f7a62");
        assert!(parsed.custom_theme.is_none());

        let custom_override = CustomThemeOverrides::from_json(
            r##"{"name":"Rosé Lab","base_palette":"rose_pine","light":{"primary":"#907aa9"}}"##,
        )
        .expect("valid custom theme");
        let prefs = PersistedPrefs {
            base_palette: BasePalette::RosePine,
            contrast_level: ContrastLevel::High,
            corner_style: CornerStyle::Sharp,
            item_header_style: ItemHeaderStyle::Transparent,
            journal_color_style: JournalColorStyle::Custom,
            custom_journal: "#286983".into(),
            custom_theme: Some(custom_override.clone()),
            ..PersistedPrefs::default()
        };
        let encoded = serde_json::to_string_pretty(&prefs).expect("serialize prefs");
        let decoded: PersistedPrefs = serde_json::from_str(&encoded).expect("deserialize prefs");
        assert_eq!(decoded.base_palette, BasePalette::RosePine);
        assert_eq!(decoded.contrast_level, ContrastLevel::High);
        assert_eq!(decoded.corner_style, CornerStyle::Sharp);
        assert_eq!(decoded.item_header_style, ItemHeaderStyle::Transparent);
        assert_eq!(decoded.journal_color_style, JournalColorStyle::Custom);
        assert_eq!(decoded.custom_journal, "#286983");
        assert_eq!(decoded.custom_theme, Some(custom_override));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn export_import_clear_and_reset_custom_theme_helpers() {
        // Verify public GPUI method signatures expected by Settings UI.
        let _: fn(&AppState) -> String = AppState::export_current_theme_json;
        let _: fn(&mut AppState, &str, &mut Context<AppState>) -> Result<String, String> =
            AppState::import_custom_theme_json;
        let _: fn(&mut AppState, &mut Context<AppState>) = AppState::clear_custom_theme;
        let _: fn(&mut AppState, &mut Context<AppState>) = AppState::reset_appearance_defaults;

        let mut st = AppState::open(None, true).expect("demo state");
        st.theme_mode = ThemeMode::Dark;
        st.base_palette = BasePalette::RosePine;
        st.contrast_level = ContrastLevel::High;
        st.corner_style = CornerStyle::Subtle;
        st.item_header_style = ItemHeaderStyle::Neutral;
        st.journal_color_style = JournalColorStyle::Accent;

        let exported = st.export_current_theme_json();
        let parsed = CustomThemeOverrides::from_json(&exported).expect("valid exported theme");
        assert_eq!(parsed.base_palette, Some(BasePalette::RosePine));
        assert_eq!(parsed.contrast, Some(ContrastLevel::High));
        assert_eq!(parsed.corners, Some(CornerStyle::Subtle));
        assert_eq!(parsed.item_header, Some(ItemHeaderStyle::Neutral));

        let summary = st
            .apply_custom_theme_json_inner(
                r##"{"name":"My Theme","light":{"canvas":"#faf6ee","primary":"#2b5fa8"},"dark":{"canvas":"#191724","primary":"#c4a7e7"}}"##,
            )
            .expect("import valid theme");
        assert_eq!(summary, "Applied custom theme 'My Theme' (4 overrides)");
        assert!(st.custom_theme.is_some());
        let tokens = st.build_theme_tokens();
        assert_eq!(tokens.canvas, gpui::rgb(0x191724).into());
        assert_eq!(tokens.primary, gpui::rgb(0xC4A7E7).into());

        // Malformed hex must fail without replacing existing custom theme.
        let err = st
            .apply_custom_theme_json_inner(r##"{"light":{"canvas":"bad"}}"##)
            .unwrap_err();
        assert!(err.contains("light.canvas"), "unexpected err: {err}");
        assert_eq!(
            st.custom_theme.as_ref().and_then(|c| c.name.as_deref()),
            Some("My Theme")
        );

        // Clearing custom theme removes overrides; resetting appearance preserves theme_mode.
        st.custom_theme = None;
        assert!(st.custom_theme.is_none());
        st.reset_appearance_fields();
        assert_eq!(st.theme_mode, ThemeMode::Dark);
        assert_eq!(st.base_palette, BasePalette::Paper);
        assert_eq!(st.contrast_level, ContrastLevel::Standard);
        assert_eq!(st.corner_style, CornerStyle::Rounded);
        assert_eq!(st.item_header_style, ItemHeaderStyle::Tinted);
        assert_eq!(st.journal_color_style, JournalColorStyle::Teal);
        assert_eq!(st.custom_journal, "#1f7a62");
        assert!(st.custom_theme.is_none());
    }

    #[test]
    fn universal_picker_pin_and_edge_tab_prefs_backward_compat_and_round_trip() {
        let legacy = json!({
            "theme_mode": "light",
            "color_scheme": "paper",
            "custom_accent": "#2f6fdc",
            "font_choice": "inter",
            "base_font_size": 13.0,
            "view_mode": "cards",
            "group_by": "year",
            "sort_levels": [{ "key": "year", "dir": "desc" }],
            "qmode": "titleCreatorYear",
            "left_open": true,
            "right_open": true,
            "sidebar_width": 244.0,
            "itempane_width": 390.0,
            "cite_engine": "citeproc-rs",
            "cite_style": "apa",
            "card_density": "comfortable",
            "show_unread_dots": true
        });
        let parsed: PersistedPrefs = serde_json::from_value(legacy).expect("legacy prefs");
        assert!(!parsed.universal_picker_pinned);
        assert!(!parsed.universal_picker_edge_tab_enabled);
        assert_eq!(
            parsed.edge_cite_sidebar_width,
            default_edge_cite_sidebar_width()
        );

        let custom = PersistedPrefs {
            universal_picker_pinned: true,
            universal_picker_edge_tab_enabled: true,
            edge_cite_sidebar_width: 480.0,
            ..PersistedPrefs::default()
        };
        let encoded = serde_json::to_string(&custom).expect("serialize prefs");
        let decoded: PersistedPrefs = serde_json::from_str(&encoded).expect("deserialize prefs");
        assert!(decoded.universal_picker_pinned);
        assert!(decoded.universal_picker_edge_tab_enabled);
        assert_eq!(decoded.edge_cite_sidebar_width, 480.0);

        // Verify public AppState method signatures expected by UI and window shell.
        let _: fn(&mut AppState, bool, &mut Context<AppState>) =
            AppState::set_universal_picker_pinned;
        let _: fn(&mut AppState, bool, &mut Context<AppState>) =
            AppState::set_universal_picker_edge_tab_enabled;
        let _: fn(&mut AppState, bool, &mut Context<AppState>) =
            AppState::set_edge_cite_sidebar_open;
        let _: fn(&mut AppState, bool, bool, &mut Context<AppState>) =
            AppState::set_edge_cite_sidebar_open_with_focus;
        let _: fn(&mut AppState, f32, &mut Context<AppState>) =
            AppState::set_edge_cite_sidebar_width;
        let _: fn(&mut AppState, &mut Context<AppState>) = AppState::toggle_edge_cite_sidebar;
        let _: fn(&AppState, u64, bool, &mut Context<AppState>) =
            AppState::trigger_system_paste_and_reopen;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn apply_deleted_changes_updates_child_and_standalone_notes_without_full_reload() {
        let backend: Box<dyn SqlBackend> =
            Box::new(RusqliteBackend::open_library(":memory:").expect("memory sqlite"));
        let mut st = AppState::open_with_backend(backend, ":memory:".into(), true, true)
            .expect("open_with_backend succeeds");

        // 1. Create a child note on the first item, select the parent, and cache its children.
        let parent_key = st.items[0].key.clone();
        let mut note_map = Map::new();
        note_map.insert("itemType".into(), json!("note"));
        note_map.insert("parentItem".into(), json!(parent_key));
        note_map.insert("note".into(), json!("<p>quick note</p>"));
        let child_det = create_item(
            &*st.db,
            &note_map,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create child note");
        let child_key = child_det.data["key"].as_str().unwrap().to_owned();

        st.reload_items_sync();
        st.primary_selected = Some(parent_key.clone());
        st.load_selected_detail_sync();
        let initial_notes = st
            .items
            .iter()
            .find(|i| i.key == parent_key)
            .unwrap()
            .note_count;
        st.item_children.insert(
            parent_key.clone(),
            st.selected_detail.as_ref().unwrap().children.clone(),
        );
        st.editing_note_key = Some(child_key.clone());

        // Trash the child note: in-memory patch handles everything with no reload needed.
        let changes =
            db_set_items_deleted(&*st.db, std::slice::from_ref(&child_key), true).unwrap();
        let needs_reload = st.apply_deleted_changes_in_memory(&changes, true);
        assert!(
            !needs_reload,
            "trashing an untagged child note in MyLibrary must not trigger a full reload"
        );
        assert_eq!(
            st.items
                .iter()
                .find(|i| i.key == parent_key)
                .unwrap()
                .note_count,
            initial_notes - 1
        );
        assert!(
            !st.selected_detail
                .as_ref()
                .unwrap()
                .children
                .iter()
                .any(|c| c.key == child_key)
        );
        assert!(
            !st.item_children
                .get(&parent_key)
                .unwrap()
                .iter()
                .any(|c| c.key == child_key)
        );
        assert!(st.editing_note_key.is_none());

        // 2. Create and trash a standalone note in a collection: also no reload needed.
        let coll_key = st.collections[0].key.clone();
        let mut standalone_map = Map::new();
        standalone_map.insert("itemType".into(), json!("note"));
        standalone_map.insert("note".into(), json!("<p>standalone</p>"));
        standalone_map.insert("collections".into(), json!([coll_key]));
        let standalone_det = create_item(
            &*st.db,
            &standalone_map,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create standalone note");
        let standalone_key = standalone_det.data["key"].as_str().unwrap().to_owned();
        st.reload_all_sync();
        let before_items = st.items.len();
        let before_total = st.total_items;
        let before_coll_count = st
            .collections
            .iter()
            .find(|c| c.key == coll_key)
            .unwrap()
            .item_count;

        let changes =
            db_set_items_deleted(&*st.db, std::slice::from_ref(&standalone_key), true).unwrap();
        let needs_reload = st.apply_deleted_changes_in_memory(&changes, true);
        assert!(
            !needs_reload,
            "trashing an untagged standalone note in MyLibrary must not trigger a full reload"
        );
        assert_eq!(st.items.len(), before_items - 1);
        assert_eq!(st.total_items, before_total - 1);
        assert!(!st.items.iter().any(|i| i.key == standalone_key));
        assert_eq!(
            st.collections
                .iter()
                .find(|c| c.key == coll_key)
                .unwrap()
                .item_count,
            before_coll_count - 1
        );

        // 3. When a search filter is active, an async reload IS requested.
        st.filter_query = "standalone".to_owned();
        let restored =
            db_set_items_deleted(&*st.db, std::slice::from_ref(&standalone_key), false).unwrap();
        assert!(st.apply_deleted_changes_in_memory(&restored, false));
    }

    #[test]
    fn selection_cache_handles_large_selections_and_direct_mutations() {
        let mut st = AppState::open(None, true).expect("demo state");
        assert!(!st.items.is_empty());

        // Single / empty checks
        st.selected_keys.clear();
        assert!(!st.all_items_selected());
        assert!(!st.is_selected(&st.items[0].key));

        // Select all loaded items
        let all: Vec<String> = st.items.iter().map(|it| it.key.clone()).collect();
        st.selected_keys = all.clone();
        assert!(st.all_items_selected());
        for k in &all {
            assert!(st.is_selected(k));
        }

        // Large selection (> 16) exercises the cached HashSet path and direct external mutation detection.
        let mut many: Vec<String> = (0..32).map(|i| format!("FAKEKEY{i:02}")).collect();
        st.selected_keys = many.clone();
        assert!(st.is_selected("FAKEKEY00"));
        assert!(st.is_selected("FAKEKEY16"));
        assert!(st.is_selected("FAKEKEY31"));
        assert!(!st.is_selected("NOTHERE"));
        assert!(!st.all_items_selected());

        // Direct external mutation of pub selected_keys must never observe stale cache entries.
        many[0] = "REPLACED00".to_owned();
        st.selected_keys = many;
        assert!(st.is_selected("REPLACED00"));
        assert!(!st.is_selected("FAKEKEY00"));

        // Direct in-place mutation (push/clear) also refreshes cleanly.
        st.selected_keys.push("ADDED32".to_owned());
        assert!(st.is_selected("ADDED32"));
        st.selected_keys.clear();
        assert!(!st.is_selected("ADDED32"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn single_row_note_and_field_updates_avoid_full_list_reload() {
        let backend: Box<dyn SqlBackend> =
            Box::new(RusqliteBackend::open_library(":memory:").expect("memory sqlite"));
        let mut st = AppState::open_with_backend(backend, ":memory:".into(), true, true)
            .expect("open_with_backend succeeds");
        st.sort_levels = vec![SortLevel {
            key: "dateAdded".to_owned(),
            dir: SortDir::Desc,
        }];
        st.group_by = GroupBy::Year;
        st.reload_items_sync();

        let parent_key = st.items[0].key.clone();
        st.primary_selected = Some(parent_key.clone());
        st.load_selected_detail_sync();

        // 1. Child note edit updates parent detail and cached children without re-querying list.
        let mut child_map = Map::new();
        child_map.insert("itemType".into(), json!("note"));
        child_map.insert("parentItem".into(), json!(parent_key));
        child_map.insert("note".into(), json!("<p>initial child note</p>"));
        let child_created = create_item(
            &*st.db,
            &child_map,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create child note");
        let child_key = child_created.data["key"].as_str().unwrap().to_owned();
        st.load_selected_detail_sync();
        st.item_children.insert(
            parent_key.clone(),
            st.selected_detail.as_ref().unwrap().children.clone(),
        );

        let mut note_patch = Map::new();
        note_patch.insert("note".into(), json!("<p>updated child note title</p>"));
        let patched_child = patch_item(&*st.db, &child_key, &note_patch).expect("patch child note");
        let needs_requery = st.apply_patched_item_in_place(&child_key, "note", patched_child);
        assert!(
            !needs_requery,
            "child note save must not trigger a full list requery"
        );
        assert!(
            st.selected_detail
                .as_ref()
                .unwrap()
                .children
                .iter()
                .any(|c| c.key == child_key && c.title.contains("updated child note title"))
        );
        assert!(
            st.item_children
                .get(&parent_key)
                .unwrap()
                .iter()
                .any(|c| c.key == child_key && c.title.contains("updated child note title"))
        );

        // 2. Standalone note edit updates ONLY that single row in `self.items` in place.
        let mut standalone_map = Map::new();
        standalone_map.insert("itemType".into(), json!("note"));
        standalone_map.insert("note".into(), json!("<p>standalone v1</p>"));
        let standalone_created = create_item(
            &*st.db,
            &standalone_map,
            Some(st.library_id),
            CreateItemOptions::default(),
        )
        .expect("create standalone note");
        let standalone_key = standalone_created.data["key"].as_str().unwrap().to_owned();
        st.reload_items_sync();
        st.primary_selected = Some(standalone_key.clone());
        st.load_selected_detail_sync();
        let rev_before = st.items_revision;

        let mut sn_patch = Map::new();
        sn_patch.insert("note".into(), json!("<p>standalone v2 heading</p>"));
        let patched_sn = patch_item(&*st.db, &standalone_key, &sn_patch).expect("patch standalone");
        let needs_requery = st.apply_patched_item_in_place(&standalone_key, "note", patched_sn);
        assert!(!needs_requery);
        assert!(st.items_revision > rev_before);
        let row = st.items.iter().find(|i| i.key == standalone_key).unwrap();
        assert_eq!(row.title, "standalone v2 heading");
        assert_eq!(
            st.selected_detail
                .as_ref()
                .and_then(|d| d.data.get("note"))
                .and_then(Value::as_str),
            Some("<p>standalone v2 heading</p>")
        );

        // 3. Top-level field edit updates `ItemSummary` in place; only sort/group/filter fields request requery.
        st.primary_selected = Some(parent_key.clone());
        st.load_selected_detail_sync();
        let mut doi_patch = Map::new();
        doi_patch.insert("DOI".into(), json!("10.1000/in-place-test"));
        let patched_doi = patch_item(&*st.db, &parent_key, &doi_patch).expect("patch DOI");
        assert!(
            !st.apply_patched_item_in_place(&parent_key, "DOI", patched_doi),
            "editing DOI when sorted by dateAdded / grouped by year must not requery"
        );
        let parent_row = st.items.iter().find(|i| i.key == parent_key).unwrap();
        assert_eq!(
            parent_row
                .fields
                .as_ref()
                .and_then(|f| f.get("DOI"))
                .and_then(Value::as_str),
            Some("10.1000/in-place-test")
        );

        // Editing `date` while grouped by Year updates year in place AND signals requery for group buckets.
        let mut date_patch = Map::new();
        date_patch.insert("date".into(), json!("2031-04-05"));
        let patched_date = patch_item(&*st.db, &parent_key, &date_patch).expect("patch date");
        assert!(
            st.apply_patched_item_in_place(&parent_key, "date", patched_date),
            "editing date while grouped by Year must request a list/group refresh"
        );
        let parent_row = st.items.iter().find(|i| i.key == parent_key).unwrap();
        assert_eq!(parent_row.year, Some(2031));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn db_path_for_readonly_reflects_background_reads_policy() {
        let demo = AppState::open(None, true).expect("demo state");
        assert_eq!(demo.db_path_for_readonly(), None);

        let dir = std::env::temp_dir().join(format!(
            "zinc-ro-path-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("library.sqlite").to_string_lossy().into_owned();
        let sync_st = AppState::open(Some(db_file.clone()), false).expect("sync file-backed state");
        assert_eq!(sync_st.db_path_for_readonly(), None);
        drop(sync_st);

        let fast_st =
            AppState::open_fast(Some(db_file.clone()), false).expect("fast file-backed state");
        assert_eq!(
            fast_st.db_path_for_readonly().as_deref(),
            Some(db_file.as_str())
        );
        drop(fast_st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persisted_prefs_custom_titlebar_defaults_and_round_trips() {
        assert!(PersistedPrefs::default().custom_titlebar);

        let legacy = json!({
            "theme_mode": "light",
            "color_scheme": "paper",
            "custom_accent": "#2f6fdc",
            "font_choice": "inter",
            "base_font_size": 13.0,
            "view_mode": "cards",
            "group_by": "year",
            "sort_levels": [{ "key": "year", "dir": "desc" }],
            "qmode": "titleCreatorYear",
            "left_open": true,
            "right_open": true,
            "sidebar_width": 244.0,
            "itempane_width": 390.0,
            "cite_engine": "citeproc-rs",
            "cite_style": "apa",
            "card_density": "comfortable",
            "show_unread_dots": true
        });
        let parsed: PersistedPrefs = serde_json::from_value(legacy).expect("legacy prefs");
        assert!(parsed.custom_titlebar);

        let custom = PersistedPrefs {
            custom_titlebar: false,
            ..PersistedPrefs::default()
        };
        let encoded = serde_json::to_string(&custom).expect("serialize prefs");
        let decoded: PersistedPrefs = serde_json::from_str(&encoded).expect("deserialize prefs");
        assert!(!decoded.custom_titlebar);
    }

    #[test]
    fn persisted_prefs_pdf_gpu_rendering_defaults_true_and_round_trips() {
        assert!(PersistedPrefs::default().pdf_gpu_rendering);

        let legacy = json!({
            "theme_mode": "light",
            "color_scheme": "paper",
            "custom_accent": "#2f6fdc",
            "font_choice": "inter",
            "base_font_size": 13.0,
            "view_mode": "cards",
            "group_by": "year",
            "sort_levels": [{ "key": "year", "dir": "desc" }],
            "qmode": "titleCreatorYear",
            "left_open": true,
            "right_open": true,
            "sidebar_width": 244.0,
            "itempane_width": 390.0,
            "cite_engine": "citeproc-rs",
            "cite_style": "apa",
            "card_density": "comfortable",
            "show_unread_dots": true
        });
        let parsed: PersistedPrefs = serde_json::from_value(legacy).expect("legacy prefs");
        assert!(parsed.pdf_gpu_rendering);

        let custom = PersistedPrefs {
            pdf_gpu_rendering: false,
            ..PersistedPrefs::default()
        };
        let encoded = serde_json::to_string(&custom).expect("serialize prefs");
        let decoded: PersistedPrefs = serde_json::from_str(&encoded).expect("deserialize prefs");
        assert!(!decoded.pdf_gpu_rendering);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn storage_file_lookup_rejects_path_traversal_and_bad_keys() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "zinc-storage-traversal-{}-{nanos}",
            std::process::id()
        ));
        let storage = root.join("storage");
        let item_dir = storage.join("ABCD1234");
        std::fs::create_dir_all(&item_dir).expect("create storage dir");
        let secret = storage.join("secret.txt");
        let outside_secret = root.join("outside.txt");
        let valid = item_dir.join("paper.pdf");
        std::fs::write(&secret, b"secret").expect("write secret");
        std::fs::write(&outside_secret, b"outside").expect("write outside secret");
        std::fs::write(&valid, b"%PDF-1.4").expect("write valid pdf");

        assert!(is_safe_storage_key("ABCD1234"));
        assert!(is_safe_storage_key("key_1-2"));
        for bad_key in [
            "",
            ".",
            "..",
            "../other",
            "a/b",
            "a\\b",
            "C:ABCD",
            "key\0id",
            "bad key",
        ] {
            assert!(!is_safe_storage_key(bad_key), "expected unsafe key {bad_key:?}");
            assert_eq!(
                locate_file_in_storage_dir(&storage, bad_key, Some("paper.pdf")),
                None,
                "unsafe key {bad_key:?} must be rejected"
            );
        }

        for bad_name in [
            ".",
            "..",
            "../secret.txt",
            "storage:../secret.txt",
            "../../outside.txt",
            "..\\secret.txt",
            "/etc/passwd",
            "C:\\Windows\\win.ini",
            "C:secret.txt",
            "\\\\server\\share\\file.pdf",
            "sub/paper.pdf",
            "paper\0.pdf",
        ] {
            assert!(
                !is_safe_storage_filename(bad_name.strip_prefix("storage:").unwrap_or(bad_name)),
                "expected unsafe filename {bad_name:?}"
            );
            assert_eq!(
                locate_file_in_storage_dir(&storage, "ABCD1234", Some(bad_name)),
                None,
                "unsafe filename {bad_name:?} must be rejected"
            );
        }

        let found = locate_file_in_storage_dir(&storage, "ABCD1234", Some("storage:paper.pdf"));
        assert_eq!(found, Some(valid.to_string_lossy().into_owned()));
        let found_plain = locate_file_in_storage_dir(&storage, "ABCD1234", Some("paper.pdf"));
        assert_eq!(found_plain, Some(valid.to_string_lossy().into_owned()));

        #[cfg(unix)]
        {
            let link_dir = storage.join("LINKED01");
            std::fs::create_dir_all(&link_dir).expect("create symlink test dir");
            let escape_link = link_dir.join("escape.pdf");
            std::os::unix::fs::symlink(&outside_secret, &escape_link).expect("create symlink");
            assert_eq!(
                locate_file_in_storage_dir(&storage, "LINKED01", Some("escape.pdf")),
                None,
                "symlink escaping storage_dir must be rejected"
            );
            assert_eq!(
                locate_file_in_storage_dir(&storage, "LINKED01", None),
                None,
                "fallback scan must ignore symlink escaping storage_dir"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_collections_dedup_mru_cap_and_full_paths() {
        let mut st = AppState::open(None, true).expect("demo state");
        st.collections = vec![
            Collection {
                key: "ROOT1".into(),
                name: "Medicine".into(),
                parent_key: None,
                item_count: 0,
                library_id: None,
            },
            Collection {
                key: "CHILD1".into(),
                name: "Surgery".into(),
                parent_key: Some("ROOT1".into()),
                item_count: 0,
                library_id: None,
            },
            Collection {
                key: "GRAND1".into(),
                name: "Transplant".into(),
                parent_key: Some("CHILD1".into()),
                item_count: 0,
                library_id: None,
            },
            Collection {
                key: "C4".into(),
                name: "Four".into(),
                parent_key: None,
                item_count: 0,
                library_id: None,
            },
            Collection {
                key: "C5".into(),
                name: "Five".into(),
                parent_key: None,
                item_count: 0,
                library_id: None,
            },
            Collection {
                key: "C6".into(),
                name: "Six".into(),
                parent_key: None,
                item_count: 0,
                library_id: None,
            },
        ];

        for k in ["ROOT1", "CHILD1", "GRAND1", "C4", "C5", "C6", "GRAND1", "  "] {
            st.record_recent_collection(k);
        }
        assert_eq!(
            st.recent_collection_keys,
            vec!["GRAND1", "C6", "C5", "C4", "CHILD1"]
        );
        assert_eq!(
            st.recent_collections_with_paths(),
            vec![
                ("GRAND1".into(), "Medicine / Surgery / Transplant".into()),
                ("C6".into(), "Six".into()),
                ("C5".into(), "Five".into()),
                ("C4".into(), "Four".into()),
                ("CHILD1".into(), "Medicine / Surgery".into()),
            ]
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn group_library_gate_and_quota_banner_defaults() {
        let mut st = AppState::open(None, true).expect("demo state");
        assert!(st.pending_group_attachment_confirm.is_none());
        assert!(st.storage_quota_exceeded.is_none());
        assert_eq!(st.group_library_name_for_id(USER_LIBRARY), None);

        st.libraries.push(Library {
            id: 7,
            library_type: zn_db::db::libraries::LibraryType::Group,
            group_id: Some(42),
            name: "Lab Group".into(),
            editable: true,
            files_editable: true,
            removed: false,
        });
        assert_eq!(
            st.group_library_name_for_id(7).as_deref(),
            Some("Lab Group")
        );
        assert_eq!(
            st.group_library_name_for_id(99).as_deref(),
            Some("Shared group library")
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn relate_and_unrelate_multiple_items_symmetrically() {
        let db = RusqliteBackend::open_library(":memory:").expect("memory db");
        let a = create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Paper A" })
                .as_object()
                .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .unwrap();
        let b = create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Paper B" })
                .as_object()
                .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .unwrap();
        let c = create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Paper C" })
                .as_object()
                .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .unwrap();
        let ka = a.data.get("key").and_then(Value::as_str).unwrap().to_owned();
        let kb = b.data.get("key").and_then(Value::as_str).unwrap().to_owned();
        let kc = c.data.get("key").and_then(Value::as_str).unwrap().to_owned();
        let keys = vec![ka.clone(), kb.clone(), kc.clone()];

        assert_eq!(relate_item_keys_in_db(&db, &keys, true), (2, 0));
        for k in &keys {
            let det = get_item_detail(&db, k).unwrap().unwrap();
            let rel: HashSet<String> = det
                .related
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.key)
                .collect();
            let expected: HashSet<String> = keys.iter().filter(|x| *x != k).cloned().collect();
            assert_eq!(rel, expected, "item {k} should relate to all other selected items");
        }

        assert_eq!(relate_item_keys_in_db(&db, &keys, false), (2, 0));
        for k in &keys {
            let det = get_item_detail(&db, k).unwrap().unwrap();
            assert!(
                det.related.unwrap_or_default().is_empty(),
                "item {k} should have no remaining relations"
            );
        }
        assert_eq!(relate_item_keys_in_db(&db, std::slice::from_ref(&ka), true), (0, 0));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn global_undo_redo_across_fields_tags_collections_trash_and_hooks(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            let mut map = Map::new();
            map.insert("itemType".into(), json!("journalArticle"));
            map.insert("title".into(), json!("Before Undo"));
            let key = create_item(&*st.db, &map, Some(USER_LIBRARY), CreateItemOptions::default())
                .unwrap()
                .data
                .get("key")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            let col = create_collection(
                &*st.db,
                "Undo Reading",
                None,
                Some(USER_LIBRARY),
                CreateCollectionOptions::default(),
            )
            .unwrap();

            st.patch_item_field(&key, "title", json!("After Undo"), cx);
            assert_eq!(st.undo_label(), Some("Edit title"));
            assert!(st.undo(cx));
            assert_eq!(
                get_item_detail(&*st.db, &key)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("title")
                    .and_then(Value::as_str),
                Some("Before Undo")
            );
            assert!(st.redo(cx));
            assert_eq!(
                get_item_detail(&*st.db, &key)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("title")
                    .and_then(Value::as_str),
                Some("After Undo")
            );

            st.add_tag_to_item(&key, "review", cx);
            assert!(st.undo(cx));
            assert!(get_item_detail(&*st.db, &key).unwrap().unwrap().tags.is_empty());
            assert!(st.redo(cx));
            assert_eq!(get_item_detail(&*st.db, &key).unwrap().unwrap().tags[0].tag, "review");

            st.add_items_to_collection(std::slice::from_ref(&key), &col.key, cx);
            assert!(st.undo(cx));
            assert!(
                !get_item_detail(&*st.db, &key)
                    .unwrap()
                    .unwrap()
                    .collections
                    .contains(&col.key)
            );
            assert!(st.redo(cx));
            assert!(
                get_item_detail(&*st.db, &key)
                    .unwrap()
                    .unwrap()
                    .collections
                    .contains(&col.key)
            );

            st.set_items_deleted(std::slice::from_ref(&key), true, cx);
            assert!(st.undo(cx));
            assert!(
                !get_item_detail(&*st.db, &key)
                    .unwrap()
                    .unwrap()
                    .data
                    .get("deleted")
                    .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
                    .unwrap_or(false)
            );

            st.record_reader_annotation_undo(
                "Add Highlight".into(),
                "ATTKEY11".into(),
                None,
                Some(json!({ "id": "ANN00001" })),
                cx,
            );
            assert_eq!(st.undo_label(), Some("Add Highlight"));

            st.push_plugin_undo(
                "Plugin Action".into(),
                "demo.plugin".into(),
                "undo-1".into(),
                "redo-1".into(),
                cx,
            );
            assert_eq!(st.undo_label(), Some("Plugin Action"));
            assert!(st.undo(cx));
            assert_eq!(st.redo_label(), Some("Plugin Action"));
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn tab_pinning_reopen_closed_page_labels_switcher_and_library_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            // Add reader and note tabs.
            st.reader_tabs.push(ReaderTabInfo {
                id: "ATT1".into(),
                item_key: "ITEM1".into(),
                title: "Paper One".into(),
                file_path: None,
                content_type: "application/pdf".into(),
            });
            st.note_tabs.push(NoteTabInfo {
                id: "NOTE1".into(),
                parent_key: Some("ITEM1".into()),
                title: "Summary Note".into(),
            });
            st.sync_tab_strip_order();
            st.set_reader_item_page_label("ITEM1", "14");
            assert_eq!(
                st.open_reader_page_label_for_item("ITEM1").as_deref(),
                Some("14")
            );

            // Pin note tab -> sorts to front and blocks close_active_tab.
            let note_tab = ActiveTab::Note("NOTE1".into());
            st.toggle_pin_tab(&note_tab, cx);
            assert_eq!(st.all_tabs_in_order().first(), Some(&note_tab));
            st.active_tab = note_tab.clone();
            assert!(!st.close_active_tab(cx));
            assert!(st.note_tabs.iter().any(|t| t.id == "NOTE1"));

            // Unpin and close reader tab -> clears page label & records closed history.
            st.close_reader_tab("ATT1", cx);
            assert!(st.open_reader_page_label_for_item("ITEM1").is_none());
            assert!(st.reader_tabs.is_empty());
            assert!(st.reopen_closed_tab(cx));
            assert_eq!(st.reader_tabs.len(), 1);
            assert_eq!(st.active_tab, ActiveTab::Reader("ATT1".into()));

            // Closed tab history is capped at 25 entries.
            for i in 0..30 {
                let id = format!("nt-{i}");
                st.new_tabs.push(id.clone());
                st.close_new_tab(&id, cx);
            }
            assert_eq!(st.closed_tab_history.len(), 25);

            // Tabs switcher & new window request.
            st.open_tabs_switcher(cx);
            assert!(st.tabs_switcher_open);
            st.close_tabs_switcher(cx);
            assert!(!st.tabs_switcher_open);

            st.request_new_window(cx);
            assert!(st.take_pending_new_window_request());
            assert!(!st.take_pending_new_window_request());

            // Extra library tabs.
            let tab_id = st.open_library_tab(
                USER_LIBRARY,
                LibraryView::Unfiled,
                "Unfiled Work".into(),
                cx,
            );
            assert_eq!(st.active_library_tab_id.as_deref(), Some(tab_id.as_str()));
            assert_eq!(st.extra_library_tabs.len(), 1);
            st.close_library_tab(&tab_id, cx);
            assert!(st.extra_library_tabs.is_empty());
            assert!(st.active_library_tab_id.is_none());
            assert!(st.reopen_closed_tab(cx));
            assert_eq!(st.extra_library_tabs.len(), 1);
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn multi_view_union_query_and_structured_quick_search(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            let col_a = create_collection(
                &*st.db,
                "Union A",
                None,
                Some(USER_LIBRARY),
                CreateCollectionOptions::default(),
            )
            .unwrap();
            let col_b = create_collection(
                &*st.db,
                "Union B",
                None,
                Some(USER_LIBRARY),
                CreateCollectionOptions::default(),
            )
            .unwrap();
            let make_item = |title: &str, year: &str, author: &str, cols: Vec<String>| {
                let mut map = Map::new();
                map.insert("itemType".into(), json!("journalArticle"));
                map.insert("title".into(), json!(title));
                map.insert("date".into(), json!(year));
                map.insert(
                    "creators".into(),
                    json!([{ "creatorType": "author", "lastName": author, "firstName": "Ada" }]),
                );
                map.insert("collections".into(), json!(cols));
                create_item(&*st.db, &map, Some(USER_LIBRARY), CreateItemOptions::default())
                    .unwrap()
                    .data
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap()
                    .to_owned()
            };
            let k_shared = make_item(
                "Shared Paper",
                "2023",
                "Lovelace",
                vec![col_a.key.clone(), col_b.key.clone()],
            );
            let k_only_a = make_item("Only A", "2021", "Smith", vec![col_a.key.clone()]);
            let k_only_b = make_item("Only B", "2024", "Jones", vec![col_b.key.clone()]);

            // Select both collections -> deduplicated union of 3 items.
            st.set_view(LibraryView::Collection(col_a.key.clone()), cx);
            st.toggle_select_view(USER_LIBRARY, LibraryView::Collection(col_b.key.clone()), cx);
            let keys: HashSet<String> = st.items.iter().map(|i| i.key.clone()).collect();
            assert_eq!(keys.len(), 3);
            assert!(keys.contains(&k_shared));
            assert!(keys.contains(&k_only_a));
            assert!(keys.contains(&k_only_b));

            // Structured quick-search inside multi-view union.
            st.filter_query = "by:lovelace after:2022".into();
            st.reload_items_sync();
            assert_eq!(st.items.len(), 1);
            assert_eq!(st.items[0].key, k_shared);

            // Clear multi-view selection returns to single view.
            st.clear_multi_view_selection(cx);
            assert!(st.selected_views.is_empty());
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn plugin_blocklist_disables_and_prevents_enabling_hard_blocked_plugins(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let state = cx.update(|cx| cx.new(|_| AppState::open(None, true).expect("demo state")));
        state.update(cx, |st, cx| {
            st.plugins.plugins.push(InstalledPluginInfo {
                id: "evil.plugin".into(),
                name: "Evil Plugin".into(),
                version: "1.2.0".into(),
                enabled: true,
                description: String::new(),
                permissions: Vec::new(),
                aot_cached: false,
                pending_approval: Vec::new(),
            });
            let json = r#"{
                "schemaVersion": 1,
                "entries": [
                    {
                        "id": "evil.plugin",
                        "minVersion": "1.0.0",
                        "maxVersion": "2.0.0",
                        "reason": "Known vulnerability",
                        "severity": "hard"
                    }
                ]
            }"#;
            let count = st.load_plugin_blocklist_json(json, cx).expect("valid blocklist");
            assert_eq!(count, 1);
            assert!(
                !st.plugins
                    .plugins
                    .iter()
                    .find(|p| p.id == "evil.plugin")
                    .unwrap()
                    .enabled
            );

            // Attempting to re-enable must stay blocked.
            st.toggle_plugin_enabled("evil.plugin", cx);
            assert!(
                !st.plugins
                    .plugins
                    .iter()
                    .find(|p| p.id == "evil.plugin")
                    .unwrap()
                    .enabled
            );
        });
    }
}
