use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{Pixels, Point};
use serde::{Deserialize, Serialize};
pub use zn_services::{ConflictResolution, OAuthCallbackPayload, SyncConflict};
pub use zn_http_fetch::FullTextJobProgress;
use zn_ui_theme::tokens::{
    BasePalette, CardSurfaceStyle, ColorSchemeId, ContrastLevel, CornerStyle, CustomThemeOverrides,
    FontChoice, ItemHeaderStyle, JournalColorStyle, SectionHeaderStyle, ThemeMode, TitleFontChoice,
    default_custom_journal,
};

use crate::collection_style::{CollectionGroupKey, CollectionSortKey};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ActiveTab {
    Library,
    Reader(String),
    Note(String),
    NewTab(String),
    Settings,
    /// A chat with an assistant, by [`ChatInfo::id`](crate::ChatInfo::id).
    Chat(u64),
}

/// Split direction for a 2-pane split tab view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SplitTabOrientation {
    /// Side-by-side (left | right) with a vertical divider.
    Vertical,
    /// Top-and-bottom (top / bottom) with a horizontal divider.
    Horizontal,
}

/// Which pane has focus in a 2-pane split tab view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SplitTabPane {
    Primary,
    Secondary,
}

/// Active 2-pane split tab view state. Strictly two distinct open tabs at a time.
#[derive(Debug, Clone, PartialEq)]
pub struct TabSplitState {
    pub orientation: SplitTabOrientation,
    pub primary: ActiveTab,
    pub secondary: ActiveTab,
    pub focused: SplitTabPane,
    /// Fraction of available width (Vertical) or height (Horizontal) for `primary`, clamped to `0.20..=0.80`.
    pub ratio: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderTabInfo {
    pub id: String,
    pub item_key: String,
    pub title: String,
    pub file_path: Option<String>,
    pub content_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteTabInfo {
    pub id: String,
    pub parent_key: Option<String>,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryTabInfo {
    pub id: String,
    pub title: String,
    pub library_id: i64,
    pub view: LibraryView,
    pub filter_query: String,
    pub qmode: QuickSearchMode,
    pub selected_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTabEntry {
    pub tab: ActiveTab,
    pub title: String,
    pub reader_info: Option<ReaderTabInfo>,
    pub note_info: Option<NoteTabInfo>,
    pub library_info: Option<LibraryTabInfo>,
    pub closed_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkFieldEditMode {
    Set,
    Append,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedFieldValue {
    Empty,
    Uniform(String),
    Mixed(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFieldSummary {
    pub field: String,
    pub state: SharedFieldValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LibraryView {
    MyLibrary,
    Unfiled,
    Publications,
    Trash,
    Duplicates,
    Collection(String),
    SavedSearch(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum QuickSearchMode {
    #[default]
    TitleCreatorYear,
    Fields,
    Everything,
    Fulltext,
    Semantic,
}

impl QuickSearchMode {
    pub const ALL: &'static [QuickSearchMode] = &[
        QuickSearchMode::TitleCreatorYear,
        QuickSearchMode::Fields,
        QuickSearchMode::Everything,
        QuickSearchMode::Fulltext,
        QuickSearchMode::Semantic,
    ];

    pub fn msg_id(self) -> zn_i18n::MsgId {
        use zn_i18n::MsgId;
        match self {
            Self::TitleCreatorYear => MsgId::ListQmodeTitleCreatorYear,
            Self::Fields => MsgId::ListQmodeFields,
            Self::Everything => MsgId::ListQmodeEverything,
            Self::Fulltext => MsgId::ListCompactFulltext,
            Self::Semantic => MsgId::ListQmodeSemanticHybrid,
        }
    }

    pub fn display_label(self) -> gpui::SharedString {
        zn_ui_theme::tr(self.msg_id())
    }

    pub fn label(self) -> &'static str {
        self.msg_id().english()
    }

    pub fn db_qmode(self) -> Option<&'static str> {
        match self {
            Self::TitleCreatorYear => Some("titleCreatorYear"),
            Self::Fields => Some("fields"),
            Self::Everything => Some("everything"),
            Self::Fulltext => None,
            Self::Semantic => None,
        }
    }
}

/// Enriched neighbor returned by `AppState::similar_items_in_library`.
#[derive(Debug, Clone, PartialEq)]
pub struct SimilarLibraryItem {
    pub key: String,
    pub title: String,
    pub creators_summary: String,
    pub year: Option<i64>,
    pub item_type: String,
    pub score: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    #[default]
    Cards,
    Table,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CardDensity {
    #[default]
    Comfortable,
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CardTileMode {
    Off,
    #[default]
    PdfOrSite,
    PdfOnly,
}

/// What the cards of the List view can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardOption {
    SiteIcons,
    Star,
    Tags,
    Venue,
    Abstract,
    Doi,
    Citekey,
    Icons,
    Unread,
    OpenButton,
    WebpageButton,
    CiteButton,
    QuickCopyButton,
}

impl CardOption {
    pub fn is_button(self) -> bool {
        matches!(self, Self::OpenButton | Self::WebpageButton | Self::CiteButton | Self::QuickCopyButton)
    }
}

/// The order of the attachments of a paper, and of its notes, in the list and in the item pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChildOrder {
    /// The oldest one first.
    #[default]
    ByDate,
    ByTitle,
}

/// When Zinc makes the previews of the papers around the selected one ahead (`Settings > Layout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PreparePreviews {
    /// Not while the computer runs on its battery.
    #[default]
    PluggedIn,
    Always,
}

/// Default layout of the top header in the right-hand item pane (`Settings > Layout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ItemPaneHeaderMode {
    /// Preview sits below the title at full width (modest height leaving room to edit below).
    #[default]
    Expanded,
    /// Preview docks as a compact portrait thumbnail beside the title for maximum editing room.
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CardActions {
    pub primary: bool,
    pub webpage: bool,
    pub cite: bool,
    pub quick_copy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CardViewConfig {
    pub density: CardDensity,
    pub show_abstract: bool,
    pub show_tags: bool,
    pub tile: CardTileMode,
    pub child_order: ChildOrder,
    pub fetch_site_icons: bool,
    pub show_checkbox: bool,
    pub show_star: bool,
    pub show_venue: bool,
    pub show_doi: bool,
    pub show_citekey: bool,
    /// The line with the fields that were chosen besides the usual ones.
    pub extra_line: bool,
    pub show_icons: bool,
    pub show_actions: bool,
    pub show_unread: bool,
    pub actions: CardActions,
    /// The card is on a New Tab page. Its first button opens the item there, and is always shown.
    pub on_new_tab: bool,
}

/// The order of the citation styles in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum StyleSort {
    #[default]
    NameAsc,
    NameDesc,
    /// By the date of the style's last change, newest first.
    Updated,
}

/// How the citation styles in Settings are grouped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum StyleGroupBy {
    #[default]
    None,
    /// The first field of study that the style names.
    Field,
    /// Author-date, numeric, note.
    Type,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum GroupBy {
    None,
    #[default]
    Year,
    ItemType,
    Publication,
    FirstAuthor,
    DateAdded,
    DateModified,
    HasPdf,
    Language,
    Publisher,
}

impl GroupBy {
    pub const ALL: &'static [GroupBy] = &[
        GroupBy::None,
        GroupBy::Year,
        GroupBy::ItemType,
        GroupBy::Publication,
        GroupBy::FirstAuthor,
        GroupBy::DateAdded,
        GroupBy::DateModified,
        GroupBy::HasPdf,
        GroupBy::Language,
        GroupBy::Publisher,
    ];

    pub fn msg_id(self) -> zn_i18n::MsgId {
        use zn_i18n::MsgId;
        match self {
            Self::None => MsgId::GroupNone,
            Self::Year => MsgId::GroupByYear,
            Self::ItemType => MsgId::GroupByItemType,
            Self::Publication => MsgId::GroupByPublication,
            Self::FirstAuthor => MsgId::GroupByAuthor,
            Self::DateAdded => MsgId::GroupByDateAdded,
            Self::DateModified => MsgId::GroupByDateModified,
            Self::HasPdf => MsgId::GroupByHasPdf,
            Self::Language => MsgId::ColLanguage,
            Self::Publisher => MsgId::ColPublisher,
        }
    }

    pub fn display_label(self) -> gpui::SharedString {
        zn_ui_theme::tr(self.msg_id())
    }

    pub fn label(self) -> &'static str {
        self.msg_id().english()
    }

    pub fn api_key(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Year => Some("year"),
            Self::ItemType => Some("itemType"),
            Self::Publication => Some("publication"),
            Self::FirstAuthor => Some("firstAuthor"),
            Self::DateAdded => Some("dateAdded"),
            Self::DateModified => Some("dateModified"),
            Self::HasPdf => Some("hasPdf"),
            Self::Language => Some("language"),
            Self::Publisher => Some("publisher"),
        }
    }

    pub fn default_dir(self) -> SortDir {
        match self {
            Self::Year | Self::DateAdded | Self::DateModified => SortDir::Desc,
            _ => SortDir::Asc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    pub fn flip(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortLevel {
    pub key: String,
    pub dir: SortDir,
}

impl SortLevel {
    pub fn default_dir_for(key: &str) -> SortDir {
        match key {
            "year" | "dateAdded" | "dateModified" | "accessDate" => SortDir::Desc,
            _ => SortDir::Asc,
        }
    }

    pub fn is_numeric(key: &str) -> bool {
        matches!(
            key,
            "year" | "dateAdded" | "dateModified" | "accessDate" | "attachmentCount" | "noteCount"
        )
    }

    pub fn dir_label(&self) -> &'static str {
        Self::dir_label_for(self.dir, Self::is_numeric(&self.key))
    }

    pub fn dir_label_for(dir: SortDir, numeric: bool) -> &'static str {
        if numeric {
            match dir {
                SortDir::Asc => "↑",
                SortDir::Desc => "↓",
            }
        } else {
            match dir {
                SortDir::Asc => "A–Z",
                SortDir::Desc => "Z–A",
            }
        }
    }

    pub fn key_msg_id(key: &str) -> zn_i18n::MsgId {
        use zn_i18n::MsgId;
        match key {
            "title" => MsgId::ColTitle,
            "creator" => MsgId::ColCreator,
            "year" => MsgId::ColYear,
            "publication" | "publicationTitle" => MsgId::ColPublication,
            "dateAdded" => MsgId::ColDateAdded,
            "dateModified" => MsgId::ColDateModified,
            "itemType" => MsgId::ColItemType,
            "attachmentCount" => MsgId::ColAttachments,
            "noteCount" => MsgId::ColNotes,
            "publisher" => MsgId::ColPublisher,
            "language" => MsgId::ColLanguage,
            "citationKey" => MsgId::ColCitekey,
            "DOI" => MsgId::ColDoi,
            _ => MsgId::StateFieldGeneric,
        }
    }

    pub fn localized_key_label(key: &str) -> gpui::SharedString {
        zn_ui_theme::tr(Self::key_msg_id(key))
    }

    pub fn key_label(key: &str) -> &'static str {
        Self::key_msg_id(key).english()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CiteEngine {
    Citeproc,
    Hayagriva,
    #[default]
    #[serde(rename = "citeproc-rs")]
    CiteprocRs,
}

impl CiteEngine {
    pub fn msg_id(self) -> zn_i18n::MsgId {
        use zn_i18n::MsgId;
        match self {
            Self::Citeproc => MsgId::StateCiteEngineZotero,
            Self::Hayagriva => MsgId::StateCiteEngineQuick,
            Self::CiteprocRs => MsgId::StateCiteEngineRecommended,
        }
    }

    pub fn display_label(self) -> gpui::SharedString {
        zn_ui_theme::tr(self.msg_id())
    }

    pub fn label(self) -> &'static str {
        self.msg_id().english()
    }
}

#[derive(Debug, Clone, Default)]
pub struct PluginMenuEntry {
    pub plugin_id: String,
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub location: String, // "tools" | "item" | "collection"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PluginColumnAlign {
    #[default]
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, Default)]
pub struct PluginColumnDef {
    pub plugin_id: String,
    /// The column id in `visible_columns` and the key of a sort level: `plugin:<plugin id>:<data key>`.
    pub id: String,
    pub label: String,
    pub width: f32,
    pub align: PluginColumnAlign,
    pub sortable: bool,
    /// Sorted as numbers.
    pub numeric: bool,
    /// The first click on the header sorts descending.
    pub sort_reverse: bool,
    /// Listed in the column menu.
    pub in_picker: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PluginSectionDef {
    pub plugin_id: String,
    pub id: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Default)]
pub struct PluginReaderButton {
    pub plugin_id: String,
    pub id: String,
    pub label: String,
    pub icon: String,
}

#[derive(Debug, Clone, Default)]
pub struct InstalledPluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub description: String,
    pub permissions: Vec<String>,
    pub aot_cached: bool,
    pub pending_approval: Vec<String>,
    /// The tools for assistants it could offer now.
    pub tools: Vec<zn_wasm_runtime::PluginToolInfo>,
    /// The user offers them in AI Chat.
    pub tools_in_chat: bool,
    /// The user offers it to other AI apps: they get the tools the user agreed to.
    pub tools_for_apps: bool,
}

#[derive(Debug, Clone, Default)]
pub struct PluginUiRegistry {
    pub plugins: Vec<InstalledPluginInfo>,
    pub menus: Vec<PluginMenuEntry>,
    pub columns: Vec<PluginColumnDef>,
    pub sections: Vec<PluginSectionDef>,
    pub reader_buttons: Vec<PluginReaderButton>,
    /// (Plugin id, listener id, lifecycle generation) for native PDF selection popovers.
    pub selection_popup_listeners: Vec<(String, String, u64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceStatus {
    pub connector_running: bool,
    pub connector_port: u16,
    pub api_port: u16,
    pub zotero_port_state: zn_engine_ctl::zotero_compat::ZoteroPortState,
    pub word_processor_running: bool,
    pub word_processor_port: u16,
    pub word_processor_port_state: zn_engine_ctl::zotero_compat::ZoteroPortState,
    pub zotero_compat: zn_engine_ctl::zotero_compat::ZoteroCompatSettings,
    pub mcp_enabled: bool,
    pub translator_count: usize,
    pub citeproc_ready: bool,
    pub wasmtime_ready: bool,
    pub zotero_username: Option<String>,
}

/// Live snapshot of Zinc's web-capture pipeline for Settings > Plugins:
/// installed `.znplugin` WASM web-extractors + optional user-synced Zotero site translators.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebExtractorsStatus {
    pub translator_count: usize,
    pub web_translator_count: usize,
    pub translator_dir: Option<String>,
    pub default_translators_dir: Option<String>,
    pub translator_commit: Option<String>,
    pub translator_fetched_at: Option<String>,
    pub is_user_synced_dir: bool,
    pub sync_busy: bool,
    pub last_sync_error: Option<String>,
    pub prefer_site_translators: bool,
    pub auto_download_zotero_translators: bool,
    pub wasm_extractors: Vec<zn_wasm_runtime::WebExtractorRegistration>,
}

#[derive(Debug, Clone)]
pub struct DragItemsPayload {
    pub keys: Vec<String>,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct DragCollectionPayload {
    pub key: String,
    pub name: String,
}

/// Read-only status snapshot for the standalone `.bib` live-sync banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneBibStatus {
    pub path: String,
    pub file_name: String,
    pub last_status: String,
    pub dirty: bool,
}

#[derive(Debug, Clone)]
pub struct DuplicateGroupUi {
    pub id: String,
    pub keys: Vec<String>,
    pub title: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncState {
    Idle,
    Syncing,
    Synced(String),
    Error(String),
}

#[derive(Debug, Clone)]
pub struct SavedSearchInfo {
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SavedSearchCondition {
    pub field: String,
    pub operator: String,
    pub value: String,
}

/// The saved-search options besides all/any, kept with the search in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSearchOptions {
    #[serde(default)]
    pub include_parents_and_children: bool,
    #[serde(default)]
    pub search_subcollections: bool,
    #[serde(default)]
    pub top_level_only: bool,
    #[serde(default)]
    pub include_trash: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SavedSearchDef {
    pub key: String,
    pub name: String,
    pub match_all: bool,
    pub conditions: Vec<SavedSearchCondition>,
    pub options: SavedSearchOptions,
}

/// Active ad-hoc advanced search filter applied to the item list without saving it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActiveAdvancedSearch {
    pub match_all: bool,
    pub conditions: Vec<SavedSearchCondition>,
    pub options: SavedSearchOptions,
}

/// Individual boolean option flags on an active advanced search, used for filter-bar toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdvancedSearchOptionFlag {
    IncludeParentsAndChildren,
    SearchSubcollections,
    TopLevelOnly,
    IncludeTrash,
}

/// Seconds an Info or Success toast shows before it hides itself.
pub const TOAST_AUTO_HIDE_SECS: u64 = 5;
/// Seconds a toast updated in place (`upsert_toast`, progress) shows after its last update.
pub const TOAST_PROGRESS_AUTO_HIDE_SECS: u64 = 10;
/// Seconds an actionable app update toast stays on screen before moving to the tray only.
pub const TOAST_UPDATE_AUTO_HIDE_SECS: u64 = 12;
/// Toast rows the overlay stacks at once; older ones stay in the notification tray.
pub const TOAST_VISIBLE_LIMIT: usize = 3;
/// Notifications the tray keeps, newest first.
pub const TOAST_HISTORY_LIMIT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

impl ToastKind {
    /// Seconds this kind of toast stays on screen; `None` means until the user dismisses it.
    pub fn auto_hide_secs(self) -> Option<u64> {
        match self {
            ToastKind::Info | ToastKind::Success => Some(TOAST_AUTO_HIDE_SECS),
            ToastKind::Error => Some(TOAST_AUTO_HIDE_SECS * 2),
        }
    }
}

/// Lifecycle phase of an app update notification, driving action buttons in toasts and the notification tray.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateNotificationPhase {
    /// An update was found and can be downloaded (or opened in Settings when `manual_only`).
    Available {
        version: String,
        manual_only: bool,
    },
    /// The update is currently downloading (`received` / `total` bytes).
    Downloading {
        version: String,
        received: u64,
        total: u64,
    },
    /// The update is downloaded and ready to restart to apply (or show in Settings when `manual_only`).
    ReadyToRestart {
        version: String,
        manual_only: bool,
    },
}

/// Action requested by clicking an update notification button in a toast or the notification tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingUpdateNotificationAction {
    Download,
    RestartToUpdate,
    OpenUpdatesSettings,
    IgnoreForNow,
}

/// Optional interactive action rendered inside a toast notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastAction {
    /// Offer to download the updated local AI search model (~202 MB) or dismiss permanently.
    DownloadSemanticModel,
    /// Stop rebuilding the search index, or indexing the missing files.
    StopSearchIndex,
}

#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub id: u64,
    pub title: String,
    pub description: Option<String>,
    pub kind: ToastKind,
    /// Present for app update toasts so the overlay can render phase-appropriate action buttons.
    pub update_phase: Option<UpdateNotificationPhase>,
    /// Optional non-updater action buttons (such as downloading an updated local AI search model).
    pub action: Option<ToastAction>,
    /// The auto-hide timer that hides this toast; a newer timer makes an older one a no-op.
    pub(crate) hide_token: u64,
}

impl ToastMessage {
    pub(crate) fn new(
        id: u64,
        title: String,
        description: Option<String>,
        kind: ToastKind,
    ) -> Self {
        Self {
            id,
            title,
            description,
            kind,
            update_phase: None,
            action: None,
            hide_token: 0,
        }
    }
}

/// One notification in the tray history, newest first.
#[derive(Debug, Clone)]
pub struct NotificationEntry {
    pub id: u64,
    /// Whether this entry represents an update rather than a running job.
    pub is_update: bool,
    pub title: String,
    pub description: Option<String>,
    pub kind: ToastKind,
    /// Present for app update notifications so the tray can render phase-appropriate action buttons.
    pub update_phase: Option<UpdateNotificationPhase>,
    /// Wall-clock milliseconds when the toast first appeared.
    pub created_at_ms: i64,
    /// Counted in the bell's unread badge until the tray opens.
    pub unread: bool,
}

impl NotificationEntry {
    /// The row's relative time ("2 min ago"), read against the clock now.
    pub fn age_label(&self, now_ms: i64) -> String {
        relative_age_label(now_ms.saturating_sub(self.created_at_ms))
    }
}

/// Human relative time for a millisecond age, e.g. "just now", "2 min ago", "3 h ago", "2 d ago".
pub fn relative_age_label(age_ms: i64) -> String {
    let secs = age_ms.max(0) / 1000;
    if zn_i18n::is_english() {
        if secs < 45 {
            return "just now".to_owned();
        } else if secs < 3600 {
            return format!("{} min ago", (secs / 60).max(1));
        } else if secs < 2 * 86_400 {
            return format!("{} h ago", secs / 3600);
        } else {
            return format!("{} d ago", secs / 86_400);
        }
    }
    use zn_i18n::{Arg, MsgId};
    if secs < 45 {
        zn_i18n::t(MsgId::TimeJustNow).to_string()
    } else if secs < 3600 {
        let mins = (secs / 60).max(1);
        zn_i18n::tp(MsgId::TimeMinutesAgo, mins, &[("count", Arg::Int(mins))])
    } else if secs < 2 * 86_400 {
        let hours = secs / 3600;
        zn_i18n::tp(MsgId::TimeHoursAgo, hours, &[("count", Arg::Int(hours))])
    } else {
        let days = secs / 86_400;
        zn_i18n::tp(MsgId::TimeDaysAgo, days, &[("count", Arg::Int(days))])
    }
}

/// Wall-clock milliseconds for notification times. The browser build has no portable clock and
/// reports `0`, so its ages read "just now".
pub fn notifications_now_ms() -> i64 {
    zn_ops::maintenance::now_ms()
}

/// Progress snapshot for an off-UI-thread PDF metadata retrieval batch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PdfMetadataProgress {
    pub active: bool,
    pub total: usize,
    pub completed: usize,
    pub found: usize,
    pub failed: usize,
    pub current_title: String,
}

/// Column sizing action requested from the Classic table header context menu
/// and applied by `ItemsPaneView` using the window's text system and pane width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableColumnAction {
    AutofitColumn(String),
    AutofitAllColumns,
    FitColumnsToWindow,
}

/// The form for a new attachment in the item pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachForm {
    /// Copies a file into the library.
    StoredFile,
    /// Keeps only the path of a file.
    LinkedFile,
    WebLink,
}

#[derive(Debug, Clone)]
pub enum MenuAction {
    /// A menu entry a plugin added. `context` is what the menu was opened on.
    PluginMenuCommand {
        plugin_id: String,
        menu_id: String,
        entry_id: String,
        checked: Option<bool>,
        context: serde_json::Value,
    },
    SetQuickSearchMode(QuickSearchMode),
    SetViewMode(ViewMode),
    SetGroupBy(GroupBy),
    SetSortLevel {
        index: usize,
        key: String,
        dir: SortDir,
    },
    /// Sort the results of a full-text or semantic search; `None` for the best match first.
    SortResults(Option<SortLevel>),
    AddSortLevel {
        key: String,
    },
    RemoveSortLevel {
        index: usize,
    },
    ToggleColumn(String),
    ToggleListCheckboxes,
    SetChildOrder(ChildOrder),
    RestoreColumnOrder,
    AutofitColumn(String),
    AutofitAllColumns,
    FitColumnsToWindow,
    OpenNewItemDialog(String),
    OpenAddByIdentifierDialog,
    OpenNewCollectionDialog(Option<String>),
    OpenRenameCollectionDialog {
        key: String,
        current: String,
    },
    ConfirmDeleteCollection {
        key: String,
        name: String,
    },
    ConfirmEmptyTrash,
    ToggleShowAutoTags,
    ToggleShowHiddenGroups,
    /// Hide the group library with this id in the sidebar, or show it again.
    ToggleGroupHidden(i64),
    ClearTagFilter,
    OpenTagColorPicker(String),
    ConfirmDeleteTag(String),
    /// Delete trashed items for good, with the files they own (asks first).
    ConfirmDeletePermanently(Vec<String>),
    /// Take items out of a collection; they stay in the library (asks first).
    ConfirmRemoveItemsFromCollection {
        collection_key: String,
        keys: Vec<String>,
    },
    /// Delete every automatic tag in this library (asks first).
    ConfirmDeleteAutomaticTags,
    CopyCitation(String),
    CopyBibliography(String),
    CopyDoi(String),
    /// Put the `zinc://` links of these items on the clipboard, one per line.
    CopyLinks(Vec<String>),
    /// Put the `zinc://` link of a collection or a saved search on the clipboard.
    CopyViewLink(LibraryView),
    ToggleStar(String),
    MoveItemsToTrash(Vec<String>),
    RestoreItems(Vec<String>),
    OpenItemPrimary(String),
    OpenSettingsSection(String),
    SetThemeMode(ThemeMode),
    ToggleLeftSidebar,
    ToggleRightPane,
    ToggleMenubar,
    SyncNow,
    RebuildSearchIndex,
    IndexMissingFiles,
    OpenImportDialog,
    OpenBibFile,
    OpenExportDialog,
    OpenSavedSearchBuilder,
    /// Open the Advanced Search window with the Save / Name section already expanded.
    OpenSavedSearchBuilderForSave,
    /// Clear the active ad-hoc advanced search filter.
    ClearAdvancedSearch,
    OpenDuplicateMerge,
    /// "Merge Items…" on a hand-picked selection: open the merge pane for those items.
    OpenMergeItems(Vec<String>),
    OpenPluginManager,
    /// Open the panel with the options of this view, or close it.
    ToggleCustomisePanel,
    SetCardDensity(CardDensity),
    SetCardPreview(CardTileMode),
    ToggleCardOption(CardOption),
    /// Show a field, or a column of a plugin, in the extra line of the cards.
    ToggleCardField(String),
    ResetCardDefaults,
    OpenZoteroSignIn,
    FindFullText(String),
    #[cfg(not(target_arch = "wasm32"))]
    FindPdfViaLibrary(String),
    RetrieveMetadataForPdf(Vec<String>),
    /// Retrieve bibliographic metadata from a child PDF attachment and update its sparse parent item in place.
    RetrieveMetadataFromChildPdf {
        parent_key: String,
        attachment_key: String,
    },
    /// "Find Reference Updates…": query Crossref/OpenAlex/PubMed/arXiv/Open Library for missing metadata or preprint → published upgrades.
    FindReferenceUpdates(Vec<String>),
    /// "Duplicate Item": copy these top-level items (fields, creators, tags, collections; no children).
    DuplicateItems(Vec<String>),
    /// "Copy to…": ask for the library or collection.
    CopyItemsTo(Vec<String>),
    /// "Create Parent Item…": ask for an identifier or an item type, then move the attachment or note under the new item.
    OpenCreateParentDialog(String),
    PinCitekey(String),
    /// "Copy Citation Key": put the Quick Copy text (`\cite{key}`, `[@key]`, ...) of these items on the clipboard.
    CopyCitationKeys(Vec<String>),
    /// Make the citation keys of these items again from the formula (pinned keys stay).
    RefreshCitationKeys(Vec<String>),
    /// Rename attachment files from the configured file name pattern (or creator, year, title).
    RenameAttachmentFromMetadata(Vec<String>),
    /// "Rename File…": ask for a name, then rename the files in place.
    RenameAttachmentFile(Vec<String>),
    /// "Edit Title…": ask for the title of an attachment. Its file keeps its name.
    EditAttachmentTitle(String),
    /// "Show File": open the folder holding the attachment's file.
    ShowAttachmentFile(Vec<String>),
    /// Move (or copy) attachment files into a folder, as linked files.
    MoveAttachmentFiles {
        keys: Vec<String>,
        copy: bool,
    },
    /// Copy linked attachment files into the library's own storage folder.
    ConvertAttachmentToStored(Vec<String>),
    /// Attach the newest file in the chosen folder to each item.
    AttachNewestFile(Vec<String>),
    /// Change the creator type (Author, Editor, ...) of the creator at `index` on an item.
    SetCreatorType {
        item_key: String,
        index: usize,
        creator_type: String,
    },
    /// Move the creator at `index` to position `target` in the item's creator list.
    MoveCreator {
        item_key: String,
        index: usize,
        target: usize,
    },
    /// Move an item pane section (up, down, or to a panel elsewhere in the window).
    MoveItemSection {
        section: crate::item_sections::ItemSection,
        how: crate::item_sections::SectionMove,
    },
    RunPluginAction {
        plugin_id: String,
        action_id: String,
    },
    /// An item menu extra: Open, Locate, collections, My Publications, … (`backend::menus_extra`).
    Extra(crate::backend::menus_extra::ExtraAction),
    Noop,

    // Collection customization & organization actions
    TogglePinCollection(String),
    OpenCollectionStylePicker {
        key: String,
        tab: String,
    },
    SetCollectionColor {
        key: String,
        color: Option<String>,
    },
    SetCollectionIcon {
        key: String,
        icon: Option<String>,
    },
    SetCollectionSection {
        key: String,
        section: Option<String>,
    },
    OpenNewCollectionSectionDialog(Option<String>),
    OpenRenameCollectionSectionDialog(String),
    DeleteCollectionSection(String),
    SetStyleListSort(StyleSort),
    SetStyleListGroup(StyleGroupBy),
    SetStyleListField(Option<&'static str>),
    SetCollectionSort(CollectionSortKey),
    SetCollectionGroup(CollectionGroupKey),
    MoveCollectionToTopLevel(String),
    ExportCollection {
        key: String,
        name: String,
    },
    ConfirmDeleteCollectionAndItems {
        key: String,
        name: String,
    },

    // Saved search context actions
    EditSavedSearch(String),
    DuplicateSavedSearch(String),
    OpenRenameSavedSearchDialog {
        key: String,
        current: String,
    },
    DeleteSavedSearch(String),

    // Tag management actions
    OpenRenameTagDialog(String),
    /// "Add a Column for a Tag…", or the same dialog for the column of this tag.
    OpenTagColumnDialog(Option<String>),
    OpenMergeTagDialog(String),
    RemoveTagColor(String),

    // Utility & onboarding dialogs
    OpenShortcutHelp,
    OpenWhatsNew,
    OpenDiagnosticReport,
    OpenFirstRun,
    OpenSyncStatus,
    OpenUniversalCitePicker,
    /// Open the Citation Manager with the selected items filled in.
    OpenCitePickerWithSelection,
    /// Keep the Citation Manager at the right edge of the screen, or in a window again. Opens it.
    ToggleCitationManagerDocked,
    OpenDocumentScanner,

    // Split tab view & tab closing actions
    SplitTabVertical(Option<ActiveTab>),
    SplitTabHorizontal(Option<ActiveTab>),
    SwapSplitPanes,
    CloseTabSplit,
    /// Close the specified tab (ignores `ActiveTab::Library`).
    CloseTab(ActiveTab),
    MoveChatToSidebar(u64),
    /// Relate every pair of currently selected items to each other.
    RelateSelectedItems,
    /// Remove relations between every pair of currently selected items.
    UnrelateSelectedItems,
    // Global undo/redo & tab/window management actions
    Undo,
    Redo,
    NewWindow,
    NewLibraryTab(Option<(i64, LibraryView)>),
    TogglePinTab(ActiveTab),
    ReopenClosedTab,
    OpenTabsSwitcher,
}

/// Pending confirmation before launching a non-executable external attachment
/// belonging to a shared group library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingExternalAttachment {
    pub path: String,
    pub filename: String,
    pub library_name: String,
    /// The app that opens it, `None` for the default app.
    pub app: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum PopupMenuItem {
    Action {
        label: String,
        icon: Option<String>,
        shortcut: Option<String>,
        checked: bool,
        danger: bool,
        disabled: bool,
        action: MenuAction,
    },
    Heading(String),
    Separator,
}

/// One open cascading popout submenu panel hanging off its parent menu's `parent_index` entry.
#[derive(Debug, Clone)]
pub struct OpenSubmenu {
    /// Index into the parent menu's `items` that opened this submenu.
    pub parent_index: usize,
    pub width: f32,
    pub items: Vec<PopupMenuItem>,
    /// The entry the arrow keys are on (an index into `items`); `None` until a key moves it.
    pub highlight: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct OpenMenu {
    pub position: Point<Pixels>,
    pub width: f32,
    pub items: Vec<PopupMenuItem>,
    /// The entry the arrow keys are on (an index into `items`); `None` until a key moves it.
    pub highlight: Option<usize>,
    /// Open cascading popout submenus, shallowest (depth 1) to deepest.
    pub submenus: Vec<OpenSubmenu>,
}

impl OpenMenu {
    /// Items of the deepest active menu (the last open submenu, or the root menu).
    pub fn active_items(&self) -> &[PopupMenuItem] {
        self.submenus.last().map_or(&self.items, |sub| &sub.items)
    }

    /// Highlight index of the deepest active menu.
    pub fn active_highlight(&self) -> Option<usize> {
        self.submenus
            .last()
            .map_or(self.highlight, |sub| sub.highlight)
    }

    /// Depth of the deepest active menu (`0` = root menu, `1+` = popout submenu level).
    pub fn active_depth(&self) -> usize {
        self.submenus.len()
    }

    /// Mutable access to the deepest active menu's items and highlight.
    pub fn active_items_and_highlight_mut(&mut self) -> (&[PopupMenuItem], &mut Option<usize>) {
        if let Some(sub) = self.submenus.last_mut() {
            (&sub.items, &mut sub.highlight)
        } else {
            (&self.items, &mut self.highlight)
        }
    }
}

/// A change applied to every item in a selection.
#[derive(Debug, Clone)]
pub enum BulkEdit {
    AddTag(String),
    RemoveTag(String),
    AddToCollection(String),
    RemoveFromCollection(String),
    SetField { field: String, value: String },
    ClearField { field: String },
    MoveToTrash,
}

/// Whom a library is kept in step with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPartner {
    ZoteroOrg,
    /// Zotero on this computer.
    LocalZotero,
}

/// What one of the syncs is doing, for the status bar. One that has nothing to do has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncActivity {
    pub partner: SyncPartner,
    pub state: SyncActivityState,
    /// The current step, or what went wrong.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncActivityState {
    Running { percent: Option<u8> },
    /// zotero.org could not be reached, which is no fault of the library.
    Offline,
    Failed,
}

/// A change to the backups before a sync. The dialog lets the person accept it only after a few
/// seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupQuestion {
    /// `size` is that of the daily backups that are there, which can be deleted with it.
    TurnOff { size: Option<String> },
    /// Leave out what Zinc can make again.
    ExcludeCacheData,
}

#[derive(Debug, Clone)]
pub enum ActiveDialog {
    NewCollection {
        parent_key: Option<String>,
        initial: String,
    },
    RenameCollection {
        key: String,
        current: String,
    },
    NewItem {
        item_type: String,
    },
    AddByIdentifier,
    TagColorPicker {
        tag: String,
    },
    ConfirmEmptyTrash {
        count: i64,
    },
    /// What a library's first sync can do, and the advice to make a backup.
    ConfirmFirstSync(SyncPartner),
    ConfirmBackupChange(BackupQuestion),
    /// A permanent delete, collection removal or automatic-tag clean-up waiting to be accepted.
    TrashConfirm(crate::backend::trash_files::TrashConfirm),
    /// A question while items are being added: the item is already in the library, which of several found items to add,
    /// or where a standalone attachment or note should get its parent item.
    AddItems(crate::backend::add_items_full::AddItemsDialog),
    ConfirmDeleteCollection {
        key: String,
        name: String,
    },
    ConfirmDeleteTag {
        tag: String,
    },
    /// "Delete Saved Search", waiting to be accepted.
    ConfirmDeleteSavedSearch {
        key: String,
        name: String,
    },
    /// A program asks for something that only the person may allow.
    Question(zn_engine_ctl::PendingPrompt),
    ImportFile,
    ExportLibrary {
        scope: String,
    },
    SavedSearchBuilder,
    DuplicateMerge,
    PluginManager,
    ZoteroSignIn,

    // New dialogs (additive for full backward compatibility)
    EditSavedSearch {
        key: String,
    },
    RenameSavedSearch {
        key: String,
        current: String,
    },
    RenameTag {
        tag: String,
    },
    /// The tag and the title of a column; `tag` is that of an existing one.
    TagColumn {
        tag: Option<String>,
    },
    MergeTag {
        tag: String,
    },
    CollectionStylePicker {
        key: String,
        tab: String,
    },
    NewCollectionSection {
        assign_collection_key: Option<String>,
    },
    RenameCollectionSection {
        name: String,
    },
    ConfirmDeleteCollectionAndItems {
        key: String,
        name: String,
    },
    ShortcutHelp,
    WhatsNew,
    DiagnosticReport,
    FirstRun,
    SyncStatus,
    PluginDialog {
        plugin_id: String,
        title: String,
        subtitle: Option<String>,
        tree_json: String,
    },
    ConfirmBulkEdit {
        title: String,
        body: String,
        label: String,
        keys: Vec<String>,
        action: BulkEdit,
    },
    IntegrationDialog(zn_engine_ctl::PendingIntegrationDialog),
    ReferenceUpdates,
    DocumentScanner,
    /// "Edit Title…" of an attachment.
    EditAttachmentTitle {
        key: String,
        current_title: String,
    },
    /// Cross-platform in-app modal to rename one attachment file in place.
    RenameAttachmentFile {
        keys: Vec<String>,
        current_name: String,
    },
    /// Cross-platform in-app confirmation modal before moving or copying attachment files.
    ConfirmMoveAttachments {
        keys: Vec<String>,
        target_dir: String,
        is_copy: bool,
        /// Whether to copy the agent files of the papers too. `None`: there is nothing to ask.
        agent_files: Option<bool>,
        summary: String,
    },
    /// Cross-platform in-app confirmation modal before converting linked files to stored files.
    ConfirmConvertToStored {
        keys: Vec<String>,
        summary: String,
    },
}

fn default_true() -> bool {
    true
}

pub fn default_visible_columns() -> Vec<String> {
    vec![
        "title".into(),
        "creator".into(),
        "year".into(),
        "publicationTitle".into(),
        "dateAdded".into(),
        "attachments".into(),
    ]
}

pub fn default_column_widths() -> HashMap<String, f32> {
    let mut m = HashMap::new();
    m.insert("title".into(), 360.0);
    m.insert("creator".into(), 160.0);
    m.insert("year".into(), 72.0);
    m.insert("publicationTitle".into(), 180.0);
    m.insert("dateAdded".into(), 112.0);
    m.insert("attachments".into(), 40.0);
    m
}

/// Global graphics card acceleration policy for PDF rendering, local AI search, and OCR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsMode {
    /// Use the graphics card where helpful; individual switches still apply.
    /// Old preferences saved as `"gpu"` load as `Auto`.
    #[default]
    #[serde(alias = "gpu")]
    Auto,
    /// Turn off graphics-card acceleration for PDF rendering, local AI search, and OCR.
    Cpu,
}

impl GraphicsMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Cpu => "CPU only",
        }
    }

    pub fn label_tr(self) -> gpui::SharedString {
        zn_ui_theme::tr(match self {
            Self::Auto => zn_i18n::MsgId::ChromeImportAuto,
            Self::Cpu => zn_i18n::MsgId::StateGraphicsCpuOnly,
        })
    }
}

/// The app that opens a PDF ("Open PDFs with" in Settings > Reader).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PdfOpenWith {
    /// Zinc's own reader.
    #[default]
    Zinc,
    /// The app that the computer uses for PDFs.
    System,
    /// The app in [`PersistedPrefs::pdf_app`].
    App,
}

/// Kind of content quoted from the PDF reader into the AI chat composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatQuoteKind {
    Text,
    Figure,
    Table,
    Area,
}

/// Quote sent from the PDF reader ("Ask AI") into the AI chat composer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatQuote {
    pub item_key: String,
    pub attachment_key: String,
    pub kind: ChatQuoteKind,
    /// Locator after `cite:ITEMKEY#` (`"L120-L124"`, `"fig=2"`, `"tbl=1"`, or `"p=4"`).
    pub locator: Option<String>,
    /// 0-based PDF page index.
    pub page: usize,
    /// 1-based display page label.
    pub page_label: String,
    /// Section heading containing the quote, when known.
    pub section: Option<String>,
    /// Exact words, figure caption, or Markdown table (shortened with `"…"` past ~4,000 chars).
    pub text: String,
}

/// Option values the user chose, by assistant id and option id: a string, or `true`/`false`.
pub type ChosenOptions =
    std::collections::BTreeMap<String, std::collections::BTreeMap<String, serde_json::Value>>;

/// Persisted preferences for the optional AI Research Chat sidebar.
///
/// Off by default: when `enabled` is `false`, Zinc performs no assistant
/// discovery, starts no background processes or sockets, and sends nothing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiChatPrefs {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_executable: Option<String>,
    pub custom_args: Vec<String>,
    pub custom_env: std::collections::BTreeMap<String, String>,
    pub authorized_plugins: Vec<String>,
    /// Assistant ids for which the user has acknowledged the one-time privacy notice.
    #[serde(default)]
    pub acknowledged_agents: Vec<String>,
    /// Folders to look for assistants and their programs in, before all others.
    pub search_folders: Vec<String>,
    /// What the user chose in the menus of each assistant, such as its mode or model: assistant
    /// id, then option id, then the value.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub chosen_options: ChosenOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<f32>,
    /// The voice for reading answers aloud: empty for Read Aloud's, else `system` or `server`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub answer_voice: String,
    /// The model that looks at page pictures and rewrites answers for listening, when not the
    /// chat's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub helper_model: Option<HelperModel>,
}

/// A model of an assistant: the assistant's id, and the id and value of its model option, both
/// empty for its default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HelperModel {
    pub agent: String,
    pub option: String,
    pub value: String,
}

/// Tab of the Citation Manager's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CitationTab {
    #[default]
    Citations,
    Annotations,
    Library,
}

/// Where the person moved the Citation Manager's window to, and the size they gave it. What they
/// left alone stays automatic.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CitationWindowPlace {
    pub position: Option<(f32, f32)>,
    pub size: Option<(f32, f32)>,
    /// Stable identifier of the screen `position` is on, when the platform has one.
    pub display: Option<String>,
}

/// See [`PersistedPrefs::citation_key_format`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CitationKeyFormat {
    default: bool,
    last: bool,
    apps: Vec<String>,
}

/// The default format of the Citation Manager, the one used last, and those chosen for an app.
pub type PickerFormats = (
    zn_doc_cite::UniversalCiteFormat,
    Option<zn_doc_cite::UniversalCiteFormat>,
    std::collections::BTreeMap<String, zn_doc_cite::UniversalCiteFormat>,
);

impl PersistedPrefs {
    pub fn set_picker_formats(&mut self, (default, last, mut apps): PickerFormats) {
        use zn_doc_cite::UniversalCiteFormat::{CitationKey, PlainText};
        let is_key = |format: &zn_doc_cite::UniversalCiteFormat| *format == CitationKey;
        self.citation_key_format = CitationKeyFormat {
            default: is_key(&default),
            last: last.as_ref().is_some_and(is_key),
            apps: apps.iter().filter(|(_, f)| is_key(f)).map(|(app, _)| app.clone()).collect(),
        };
        self.universal_picker_default_format = if is_key(&default) { PlainText } else { default };
        self.universal_picker_last_format = last.filter(|f| !is_key(f));
        apps.retain(|_, f| !is_key(f));
        self.universal_picker_app_formats = apps;
    }

    pub fn picker_formats(&self) -> PickerFormats {
        use zn_doc_cite::UniversalCiteFormat::CitationKey;
        let key = &self.citation_key_format;
        let mut apps = self.universal_picker_app_formats.clone();
        apps.extend(key.apps.iter().map(|app| (app.clone(), CitationKey)));
        (
            if key.default { CitationKey } else { self.universal_picker_default_format },
            if key.last { Some(CitationKey) } else { self.universal_picker_last_format },
            apps,
        )
    }
}

/// A value this version does not know, such as one a newer Zinc saved, counts as not set. It must
/// not cost the person all their other settings.
fn known_or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// What `prefs.json` holds. A field the file lacks takes its [`Default`] value, so a file from
/// another version still loads.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_locale: Option<String>,
    pub theme_mode: ThemeMode,
    pub color_scheme: ColorSchemeId,
    pub custom_accent: String,
    pub font_choice: FontChoice,
    pub base_font_size: f32,
    #[serde(default)]
    pub title_font: TitleFontChoice,
    #[serde(default)]
    pub card_surface: CardSurfaceStyle,
    #[serde(default)]
    pub section_header: SectionHeaderStyle,
    #[serde(default)]
    pub base_palette: BasePalette,
    #[serde(default)]
    pub contrast_level: ContrastLevel,
    #[serde(default)]
    pub corner_style: CornerStyle,
    #[serde(default)]
    pub item_header_style: ItemHeaderStyle,
    #[serde(default)]
    pub journal_color_style: JournalColorStyle,
    #[serde(default = "default_custom_journal")]
    pub custom_journal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_theme: Option<CustomThemeOverrides>,
    pub view_mode: ViewMode,
    pub group_by: GroupBy,
    pub sort_levels: Vec<SortLevel>,
    pub qmode: QuickSearchMode,
    pub left_open: bool,
    pub right_open: bool,
    pub sidebar_width: f32,
    pub itempane_width: f32,
    #[serde(default)]
    pub itempane_header_mode: ItemPaneHeaderMode,
    /// Height the reader chose for the top part of the item pane. `None` uses `itempane_header_mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itempane_header_height: Option<f32>,
    pub cite_engine: CiteEngine,
    /// Zotero's "Include URLs of paper articles in references": keep the web address on journal,
    /// magazine and newspaper articles that have pages. Off by default, as in Zotero; older
    /// preference files have no such field.
    #[serde(default)]
    pub cite_paper_article_urls: bool,
    pub cite_style: String,
    #[serde(default)]
    pub style_list_sort: StyleSort,
    #[serde(default)]
    pub style_list_group: StyleGroupBy,
    pub card_density: CardDensity,
    #[serde(default)]
    pub card_tile_mode: CardTileMode,
    #[serde(default)]
    pub child_order: ChildOrder,
    #[serde(default = "default_true")]
    pub card_fetch_site_icons: bool,
    pub show_unread_dots: bool,
    #[serde(default = "default_true")]
    pub show_card_tags: bool,
    #[serde(default = "default_true")]
    pub show_card_star: bool,
    #[serde(default = "default_true")]
    pub show_card_icons: bool,
    #[serde(default)]
    pub show_card_abstract: bool,
    #[serde(default = "default_true")]
    pub show_card_venue: bool,
    #[serde(default)]
    pub show_card_doi: bool,
    #[serde(default)]
    pub show_card_citekey: bool,
    /// Fields in the extra line of the cards: names of the schema, and columns of plugins.
    #[serde(default)]
    pub card_fields: Vec<String>,
    /// The columns with a check box for a tag.
    #[serde(default)]
    pub tag_columns: Vec<crate::backend::tag_columns::TagColumn>,
    #[serde(default = "default_true")]
    pub show_card_actions: bool,
    #[serde(default = "default_true")]
    pub show_card_action_primary: bool,
    #[serde(default = "default_true")]
    pub show_card_action_webpage: bool,
    #[serde(default = "default_true")]
    pub show_card_action_cite: bool,
    #[serde(default)]
    pub show_card_action_quick_copy: bool,
    #[serde(default = "default_true")]
    pub show_list_checkboxes: bool,
    #[serde(default = "default_visible_columns")]
    pub visible_columns: Vec<String>,
    #[serde(default = "default_column_widths")]
    pub column_widths: HashMap<String, f32>,
    /// Use the rich note editor by default; false keeps the Markdown editor available.
    #[serde(default = "default_true")]
    pub native_note_editor: bool,
    /// Keyboard shortcuts the person has changed: command id to its keys (`ctrl-shift-l`).
    /// Commands not listed use their defaults; older preference files have no such field.
    #[serde(default)]
    pub shortcut_overrides: std::collections::BTreeMap<String, Vec<String>>,
    /// Order of the item pane's sections (ids, top to bottom). Empty means the default order;
    /// older preference files have no such field.
    #[serde(default)]
    pub item_section_order: Vec<String>,
    /// Order of the left sidebar's sections (ids, top to bottom). Empty means the default order;
    /// older preference files have no such field.
    #[serde(default)]
    pub sidebar_section_order: Vec<String>,
    /// Groups that the sidebar leaves out, by their id on zotero.org.
    #[serde(default)]
    pub hidden_groups: Vec<i64>,
    #[serde(default)]
    pub show_hidden_groups: bool,
    /// Ids of the item pane's collapsed sections, sorted. Older preference files have no such field.
    #[serde(default)]
    pub collapsed_itempane_sections: Vec<String>,
    /// Whether the PDF previews in the item pane's Files section ignore scrolling; the arrows still turn their pages.
    #[serde(default)]
    pub lock_preview_scrolling: bool,
    /// Whether the PDF preview at the top of the item pane shows two pages side by side.
    #[serde(default)]
    pub two_page_preview: bool,
    /// Whether the PDF previews in the item pane's Files section show two pages side by side.
    #[serde(default)]
    pub two_page_files_preview: bool,
    /// When the previews of the papers around the selected one are made ahead.
    #[serde(default)]
    pub prepare_previews: PreparePreviews,
    /// Whether the item pane shows agent files in a section of their own.
    #[serde(default = "default_true")]
    pub agent_files_section: bool,
    /// Window and sidebar choices that used to reset on every start. Older preference files have
    /// none of these fields, so each one falls back to what the app did before.
    #[serde(default)]
    pub show_menubar: bool,
    /// Merge the window title bar and caption controls into Zinc's themed top bar ("Themed window
    /// title bar" in Settings > General). Defaults to `true` across Windows, macOS, and Linux.
    #[serde(default = "default_true")]
    pub custom_titlebar: bool,
    #[serde(default = "default_true")]
    pub library_section_open: bool,
    #[serde(default = "default_true")]
    pub collections_section_open: bool,
    #[serde(default = "default_true")]
    pub searches_section_open: bool,
    #[serde(default = "default_true")]
    pub groups_section_open: bool,
    #[serde(default = "default_true")]
    pub tags_section_open: bool,
    #[serde(default = "default_true")]
    pub show_auto_tags: bool,
    /// Rubber-band stretch when a list is scrolled past its top or bottom ("Elastic scrolling" in
    /// Settings > Appearance). Older preference files have no such field.
    #[serde(default = "default_true")]
    pub elastic_scrolling: bool,
    /// Open the tabs of last time again at the start ("Reopen tabs at the start" in Settings >
    /// General). Off by default.
    #[serde(default)]
    pub reopen_tabs: bool,
    /// Ask also before one item, attachment or note goes to the Trash ("Ask before moving to the Trash" in Settings >
    /// General). Several always need a yes, and Shift+Delete never asks.
    #[serde(default = "default_true")]
    pub ask_before_trash: bool,
    /// A soft glow under the pointer on rows and cards ("Pointer glow" in Settings > Appearance).
    /// Off by default: every movement of the pointer draws the pane again.
    #[serde(default)]
    pub pointer_glow: bool,
    /// Pixels scrolled per unit of touchpad movement on Linux with Wayland ("Touchpad scrolling
    /// speed" in Settings > Appearance).
    #[serde(default = "default_touchpad_scroll_scale")]
    pub touchpad_scroll_scale: f32,
    /// Reader defaults from Settings > Reader.
    #[serde(default = "default_reader_zoom")]
    pub reader_default_zoom: String,
    #[serde(default = "default_reader_appearance")]
    pub reader_appearance: String,
    #[serde(default = "default_reader_scroll_mode")]
    pub reader_scroll_mode: String,
    #[serde(default = "default_reader_spread_mode")]
    pub reader_spread_mode: String,
    #[serde(default)]
    pub reader_open_reading_view: bool,
    #[serde(default)]
    pub pdf_open_with: PdfOpenWith,
    /// The app of [`PdfOpenWith::App`], which stays here while another way is in use.
    #[serde(default)]
    pub pdf_app: Option<String>,
    /// Global policy for offscreen `wgpu` acceleration (PDF rendering, local AI search, OCR).
    #[serde(default)]
    pub graphics_mode: GraphicsMode,
    /// Render PDF vector paths and text on the GPU when available, automatically falling back to
    /// CPU rendering for unsupported masks or hardware. Defaults to `true`.
    #[serde(default = "default_true")]
    pub pdf_gpu_rendering: bool,
    /// Run local AI search embeddings on the GPU when available. Defaults to `true`.
    #[serde(default = "default_true")]
    pub embeddings_gpu: bool,
    /// Run downloadable OCR and layout models on the GPU when available. Defaults to `true`.
    #[serde(default = "default_true")]
    pub onnx_gpu: bool,
    /// Import behaviour from Settings > General.
    #[serde(default = "default_true")]
    pub auto_attach_pdfs: bool,
    #[serde(default = "default_true")]
    pub auto_tag: bool,
    /// When optional Zotero site translators are installed, run matching site translators before
    /// Zinc's built-in HTML metadata extractor (highest Zotero compatibility, still behind
    /// dedicated WASM web-extractor plugins and falling back to built-in Rust extraction).
    #[serde(default)]
    pub prefer_site_translators: bool,
    /// Opt-in automatic on-demand download of upstream Zotero translators (AGPL-3.0, unbundled)
    /// when a saved webpage yields sparse metadata. Off by default; nothing is downloaded without
    /// explicit opt-in.
    #[serde(default)]
    pub auto_download_zotero_translators: bool,
    #[serde(default)]
    pub openurl_resolver: String,
    #[serde(default)]
    pub fulltext_settings: Option<zn_http_fetch::fulltext_sources::FullTextSettings>,
    /// Order of the item right-click menu's entries (ids, top to bottom). Empty means the default
    /// order; older preference files have no such field.
    #[serde(default)]
    pub item_menu_order: Vec<String>,
    /// Item menu entries shown at the top level (`true`) or inside "More" (`false`) differently
    /// from the default. Entries not listed use their default.
    #[serde(default)]
    pub item_menu_switches: std::collections::BTreeMap<String, bool>,
    /// Where the main window was and how big, restored at the next launch. Older preference
    /// files have no such field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_frame: Option<crate::window_frame::SavedWindowFrame>,
    /// Watched folders configuration (master toggle + per-folder import/action rules).
    #[serde(default)]
    pub watched_folders: zn_services::WatchedFoldersSettings,
    /// The citation styles chosen last, newest first. Older preference files have no such field.
    #[serde(default)]
    pub recent_cite_styles: Vec<String>,
    /// Universal Floating Citation Picker ("SmartCite Anywhere") preferences.
    #[serde(default = "default_true")]
    pub universal_picker_hotkey_enabled: bool,
    #[serde(default = "default_universal_picker_hotkey")]
    pub universal_picker_hotkey: String,
    /// Read and written with [`Self::picker_formats`] and [`Self::set_picker_formats`].
    #[serde(default, deserialize_with = "known_or_default")]
    pub universal_picker_default_format: zn_doc_cite::UniversalCiteFormat,
    #[serde(default, deserialize_with = "known_or_default")]
    pub universal_picker_last_format: Option<zn_doc_cite::UniversalCiteFormat>,
    /// Formats the user picked in place of the usual one, by the app they were citing in.
    #[serde(default, deserialize_with = "known_or_default")]
    pub universal_picker_app_formats:
        std::collections::BTreeMap<String, zn_doc_cite::UniversalCiteFormat>,
    /// Where the format is "Citation Key". Zinc before 0.11 does not know that format and would
    /// drop the whole file for its name in the fields above, which keep what it can read.
    #[serde(default)]
    pub citation_key_format: CitationKeyFormat,
    /// The Citation Manager is kept at the side of the screen instead of in a window.
    #[serde(default)]
    pub citation_manager_docked: bool,
    #[serde(default, deserialize_with = "known_or_default")]
    pub citation_manager_tab: CitationTab,
    #[serde(default, deserialize_with = "known_or_default")]
    pub citation_window: CitationWindowPlace,
    #[serde(default = "default_universal_picker_latex_command")]
    pub universal_picker_latex_command: String,
    #[serde(default)]
    pub universal_picker_pinned: bool,
    #[serde(default)]
    pub universal_picker_edge_tab_enabled: bool,
    #[serde(default = "default_edge_cite_sidebar_width")]
    pub edge_cite_sidebar_width: f32,
    /// Watched `.docx` / `.odt` / `.rtf` / `.md` manuscripts refreshed automatically on save.
    #[serde(default)]
    pub watched_documents: Vec<zn_doc_cite::DocWatchConfig>,
    /// Folders of Markdown notes, such as an Obsidian vault, whose citations are kept current.
    #[serde(default)]
    pub watched_note_folders: Vec<zn_services::CiteFolderConfig>,
    /// Settings > Read Aloud. Older preference files have no such field.
    #[serde(default)]
    pub read_aloud: crate::read_aloud::ReadAloudPrefs,
    /// Last installed Zinc release version the user has seen (for the post-update What's New modal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_version: Option<String>,
    /// Semantic & Hybrid search settings (Zotero #6012-compatible).
    #[serde(default = "default_true")]
    pub semantic_search_enabled: bool,
    #[serde(default)]
    pub semantic_index_pdf_chunks: bool,
    #[serde(default)]
    pub semantic_endpoint_url: String,
    /// Set once the user dismisses the one-time AI search model update notice after upgrading.
    #[serde(default)]
    pub semantic_model_update_dismissed: bool,
    /// Optional AI Research Chat settings (off by default).
    #[serde(default)]
    pub ai_chat: AiChatPrefs,
}

impl PersistedPrefs {
    /// What to watch, for the background engine that runs while Zinc is closed.
    pub fn cite_watch_config(&self) -> zn_services::CiteWatchConfig {
        zn_services::CiteWatchConfig {
            documents: self
                .watched_documents
                .iter()
                .filter(|doc| doc.while_closed)
                .cloned()
                .collect(),
            folders: self.watched_note_folders.clone(),
            default_style: self.cite_style.clone(),
            include_paper_urls: self.cite_paper_article_urls,
        }
    }
}

impl Default for PersistedPrefs {
    fn default() -> Self {
        Self {
            ui_locale: None,
            theme_mode: ThemeMode::Light,
            color_scheme: ColorSchemeId::Paper,
            custom_accent: "#2f6fdc".into(),
            font_choice: FontChoice::Inter,
            base_font_size: 13.0,
            title_font: TitleFontChoice::default(),
            card_surface: CardSurfaceStyle::default(),
            section_header: SectionHeaderStyle::default(),
            base_palette: BasePalette::default(),
            contrast_level: ContrastLevel::default(),
            corner_style: CornerStyle::default(),
            item_header_style: ItemHeaderStyle::default(),
            journal_color_style: JournalColorStyle::default(),
            custom_journal: default_custom_journal(),
            custom_theme: None,
            view_mode: ViewMode::Cards,
            group_by: GroupBy::Year,
            sort_levels: vec![SortLevel {
                key: "year".into(),
                dir: SortDir::Desc,
            }],
            qmode: QuickSearchMode::TitleCreatorYear,
            left_open: true,
            right_open: true,
            sidebar_width: 244.0,
            itempane_width: 390.0,
            itempane_header_mode: ItemPaneHeaderMode::default(),
            itempane_header_height: None,
            cite_engine: CiteEngine::CiteprocRs,
            cite_paper_article_urls: false,
            cite_style: "apa".into(),
            style_list_sort: StyleSort::NameAsc,
            style_list_group: StyleGroupBy::None,
            card_density: CardDensity::Comfortable,
            card_tile_mode: CardTileMode::default(),
            child_order: ChildOrder::default(),
            card_fetch_site_icons: true,
            show_unread_dots: true,
            show_card_tags: true,
            show_card_star: true,
            show_card_icons: true,
            show_card_abstract: false,
            show_card_venue: true,
            show_card_doi: false,
            show_card_citekey: false,
            card_fields: Vec::new(),
            tag_columns: Vec::new(),
            show_card_actions: true,
            show_card_action_primary: true,
            show_card_action_webpage: true,
            show_card_action_cite: true,
            show_card_action_quick_copy: false,
            show_list_checkboxes: true,
            visible_columns: default_visible_columns(),
            column_widths: default_column_widths(),
            native_note_editor: true,
            shortcut_overrides: Default::default(),
            item_section_order: Vec::new(),
            sidebar_section_order: Vec::new(),
            hidden_groups: Vec::new(),
            show_hidden_groups: false,
            collapsed_itempane_sections: Vec::new(),
            lock_preview_scrolling: false,
            two_page_preview: false,
            two_page_files_preview: false,
            prepare_previews: PreparePreviews::default(),
            agent_files_section: true,
            show_menubar: false,
            custom_titlebar: true,
            library_section_open: true,
            collections_section_open: true,
            searches_section_open: true,
            groups_section_open: true,
            tags_section_open: true,
            show_auto_tags: true,
            elastic_scrolling: true,
            reopen_tabs: false,
            ask_before_trash: true,
            pointer_glow: false,
            touchpad_scroll_scale: default_touchpad_scroll_scale(),
            reader_default_zoom: default_reader_zoom(),
            reader_appearance: default_reader_appearance(),
            reader_scroll_mode: default_reader_scroll_mode(),
            reader_spread_mode: default_reader_spread_mode(),
            reader_open_reading_view: false,
            pdf_open_with: PdfOpenWith::Zinc,
            pdf_app: None,
            graphics_mode: GraphicsMode::Auto,
            pdf_gpu_rendering: true,
            embeddings_gpu: true,
            onnx_gpu: true,
            auto_attach_pdfs: true,
            auto_tag: true,
            prefer_site_translators: false,
            auto_download_zotero_translators: false,
            openurl_resolver: String::new(),
            fulltext_settings: None,
            item_menu_order: Vec::new(),
            item_menu_switches: Default::default(),
            window_frame: None,
            watched_folders: zn_services::WatchedFoldersSettings::default(),
            recent_cite_styles: Vec::new(),
            universal_picker_hotkey_enabled: true,
            universal_picker_hotkey: default_universal_picker_hotkey(),
            universal_picker_default_format: zn_doc_cite::UniversalCiteFormat::PlainText,
            universal_picker_last_format: None,
            universal_picker_app_formats: Default::default(),
            citation_key_format: Default::default(),
            citation_manager_docked: false,
            citation_manager_tab: Default::default(),
            citation_window: Default::default(),
            universal_picker_latex_command: default_universal_picker_latex_command(),
            universal_picker_pinned: false,
            universal_picker_edge_tab_enabled: false,
            edge_cite_sidebar_width: default_edge_cite_sidebar_width(),
            watched_documents: Vec::new(),
            watched_note_folders: Vec::new(),
            read_aloud: crate::read_aloud::ReadAloudPrefs::default(),
            last_seen_version: None,
            semantic_search_enabled: true,
            semantic_index_pdf_chunks: false,
            semantic_endpoint_url: String::new(),
            semantic_model_update_dismissed: false,
            ai_chat: AiChatPrefs::default(),
        }
    }
}

pub fn default_universal_picker_hotkey() -> String {
    #[cfg(target_os = "macos")]
    {
        "Cmd+Shift+Y".into()
    }
    #[cfg(not(target_os = "macos"))]
    {
        "Ctrl+Alt+K".into()
    }
}

pub fn default_universal_picker_latex_command() -> String {
    "\\cite".into()
}

/// Minimum allowed width (logical px) for the docked right-edge citation sidebar.
pub const EDGE_CITE_SIDEBAR_MIN_W: f32 = 320.0;

/// Maximum allowed width (logical px) for the docked right-edge citation sidebar.
pub const EDGE_CITE_SIDEBAR_MAX_W: f32 = 720.0;

/// Default width (logical px) for the docked right-edge citation sidebar.
pub fn default_edge_cite_sidebar_width() -> f32 {
    380.0
}

fn default_reader_zoom() -> String {
    "fit-width".into()
}

fn default_touchpad_scroll_scale() -> f32 {
    gpui::DEFAULT_TOUCHPAD_SCROLL_SCALE
}

fn default_reader_appearance() -> String {
    "normal".into()
}

fn default_reader_scroll_mode() -> String {
    "vertical".into()
}

fn default_reader_spread_mode() -> String {
    "none".into()
}
