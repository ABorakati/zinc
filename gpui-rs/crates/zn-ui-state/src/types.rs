use gpui::{Pixels, Point};
use serde::{Deserialize, Serialize};
use zn_ui_theme::tokens::{ColorSchemeId, FontChoice, ThemeMode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveTab {
    Library,
    Reader(String),
    Settings,
}

#[derive(Debug, Clone)]
pub struct ReaderTabInfo {
    pub id: String,
    pub item_key: String,
    pub title: String,
    pub file_path: Option<String>,
    pub content_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryView {
    MyLibrary,
    Unfiled,
    Publications,
    Trash,
    Duplicates,
    Collection(String),
    SavedSearch(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum QuickSearchMode {
    #[default]
    TitleCreatorYear,
    Fields,
    Everything,
    Fulltext,
}

impl QuickSearchMode {
    pub const ALL: &'static [QuickSearchMode] = &[
        QuickSearchMode::TitleCreatorYear,
        QuickSearchMode::Fields,
        QuickSearchMode::Everything,
        QuickSearchMode::Fulltext,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::TitleCreatorYear => "Title, Creator, Year",
            Self::Fields => "All Fields & Tags",
            Self::Everything => "Everything",
            Self::Fulltext => "Full text",
        }
    }

    pub fn db_qmode(self) -> Option<&'static str> {
        match self {
            Self::TitleCreatorYear => Some("titleCreatorYear"),
            Self::Fields => Some("fields"),
            Self::Everything => Some("everything"),
            Self::Fulltext => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    #[default]
    Cards,
    Table,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CardDensity {
    #[default]
    Comfortable,
    Compact,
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

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Year => "Year",
            Self::ItemType => "Item type",
            Self::Publication => "Publication",
            Self::FirstAuthor => "First author",
            Self::DateAdded => "Date added",
            Self::DateModified => "Date modified",
            Self::HasPdf => "Has PDF",
            Self::Language => "Language",
            Self::Publisher => "Publisher",
        }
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
        matches!(key, "year" | "dateAdded" | "dateModified" | "accessDate" | "attachmentCount" | "noteCount")
    }

    pub fn dir_label(&self) -> &'static str {
        if Self::is_numeric(&self.key) {
            match self.dir {
                SortDir::Asc => "↑",
                SortDir::Desc => "↓",
            }
        } else {
            match self.dir {
                SortDir::Asc => "A–Z",
                SortDir::Desc => "Z–A",
            }
        }
    }

    pub fn key_label(key: &str) -> &'static str {
        match key {
            "title" => "Title",
            "creator" => "Creator",
            "year" => "Year",
            "publication" | "publicationTitle" => "Publication",
            "dateAdded" => "Date Added",
            "dateModified" => "Date Modified",
            "itemType" => "Item Type",
            "attachmentCount" => "Attachments",
            "noteCount" => "Notes",
            "publisher" => "Publisher",
            "language" => "Language",
            "citationKey" => "Citation Key",
            "DOI" => "DOI",
            _ => "Field",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CiteEngine {
    #[default]
    Citeproc,
    Hayagriva,
}

impl CiteEngine {
    pub fn label(self) -> &'static str {
        match self {
            Self::Citeproc => "citeproc-js (QuickJS-NG)",
            Self::Hayagriva => "Hayagriva (Rust)",
        }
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

#[derive(Debug, Clone, Default)]
pub struct PluginColumnDef {
    pub plugin_id: String,
    pub id: String,
    pub label: String,
    pub width: f32,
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
}

#[derive(Debug, Clone, Default)]
pub struct PluginUiRegistry {
    pub plugins: Vec<InstalledPluginInfo>,
    pub menus: Vec<PluginMenuEntry>,
    pub columns: Vec<PluginColumnDef>,
    pub sections: Vec<PluginSectionDef>,
    pub reader_buttons: Vec<PluginReaderButton>,
}

#[derive(Debug, Clone, Default)]
pub struct ServiceStatus {
    pub connector_running: bool,
    pub connector_port: u16,
    pub mcp_enabled: bool,
    pub translator_count: usize,
    pub citeproc_ready: bool,
    pub wasmtime_ready: bool,
    pub zotero_username: Option<String>,
    pub webdav_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DragItemsPayload {
    pub keys: Vec<String>,
    pub label: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub id: u64,
    pub title: String,
    pub description: Option<String>,
    pub kind: ToastKind,
}

#[derive(Debug, Clone)]
pub enum MenuAction {
    SetQuickSearchMode(QuickSearchMode),
    SetGroupBy(GroupBy),
    SetSortLevel { index: usize, key: String, dir: SortDir },
    AddSortLevel { key: String },
    RemoveSortLevel { index: usize },
    ToggleColumn(String),
    RestoreColumnOrder,
    OpenNewItemDialog(String),
    OpenAddByIdentifierDialog,
    OpenNewCollectionDialog(Option<String>),
    OpenRenameCollectionDialog { key: String, current: String },
    ConfirmDeleteCollection { key: String, name: String },
    ConfirmEmptyTrash,
    ToggleShowAutoTags,
    ClearTagFilter,
    OpenTagColorPicker(String),
    ConfirmDeleteTag(String),
    CopyCitation(String),
    CopyBibliography(String),
    CopyDoi(String),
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
    OpenImportDialog,
    OpenExportDialog,
    OpenSavedSearchBuilder,
    OpenDuplicateMerge,
    OpenPluginManager,
    OpenZoteroSignIn,
    FindFullText(String),
    PinCitekey(String),
    RunPluginAction { plugin_id: String, action_id: String },
    Noop,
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

#[derive(Debug, Clone)]
pub struct OpenMenu {
    pub position: Point<Pixels>,
    pub width: f32,
    pub items: Vec<PopupMenuItem>,
}

#[derive(Debug, Clone)]
pub enum ActiveDialog {
    NewCollection { parent_key: Option<String>, initial: String },
    RenameCollection { key: String, current: String },
    NewItem { item_type: String },
    AddByIdentifier,
    TagColorPicker { tag: String },
    ConfirmEmptyTrash { count: i64 },
    ConfirmDeleteCollection { key: String, name: String },
    ConfirmDeleteTag { tag: String },
    CustomizeCards,
    ImportFile,
    ExportLibrary { scope: String },
    SavedSearchBuilder,
    DuplicateMerge,
    PluginManager,
    ZoteroSignIn,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedPrefs {
    pub theme_mode: ThemeMode,
    pub color_scheme: ColorSchemeId,
    pub custom_accent: String,
    pub font_choice: FontChoice,
    pub base_font_size: f32,
    pub view_mode: ViewMode,
    pub group_by: GroupBy,
    pub sort_levels: Vec<SortLevel>,
    pub qmode: QuickSearchMode,
    pub left_open: bool,
    pub right_open: bool,
    pub sidebar_width: f32,
    pub itempane_width: f32,
    pub cite_engine: CiteEngine,
    pub cite_style: String,
    pub card_density: CardDensity,
    pub show_unread_dots: bool,
}

impl Default for PersistedPrefs {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::Light,
            color_scheme: ColorSchemeId::Paper,
            custom_accent: "#2f6fdc".into(),
            font_choice: FontChoice::Inter,
            base_font_size: 13.0,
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
            cite_engine: CiteEngine::Citeproc,
            cite_style: "apa".into(),
            card_density: CardDensity::Comfortable,
            show_unread_dots: true,
        }
    }
}
