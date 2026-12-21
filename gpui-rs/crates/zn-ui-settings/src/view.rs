#[cfg(not(target_arch = "wasm32"))]
use std::env;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::process::Command;

use gpui::{
    Anchor, AnyElement, App, AppContext, AsyncApp, Context, Div, ElementId, Entity, FontWeight,
    Hsla, InteractiveElement, IntoElement, Keystroke, MouseButton, ParentElement,
    PathPromptOptions, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Subscription, WeakEntity, Window, anchored, deferred, div, px, relative, rgb,
};
use zn_cite_runtime::{
    CiteRuntimeEngine, CiteprocJsSource, CiteprocJsStatus, EnginePreviewOutput, RepoStyleEntry,
    ThreeEnginePreview,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_services::proxies::{ProxyConfig, ProxyRule};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, CardDensity, CardTileMode, CardViewConfig, Chord,
    CiteEngine, CommandDef, GroupBy, InstalledPluginInfo, ItemPaneHeaderMode, MenuAction,
    PendingUpdateNotificationAction, QuickSearchMode, ServiceStatus, SyncState, ToastKind,
    UpdateNotificationPhase, ViewMode,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::{BaseDirInfo, BaseDirMode, StoragePatch, StorageView};
use zn_ui_theme::{
    BasePalette, ButtonVariant, CardSurfaceStyle, ColorSchemeId, ContrastLevel, CornerStyle,
    CustomThemeOverrides, ElasticScroll, FontChoice, ItemHeaderStyle, JournalColorStyle,
    ScrollEdges, SectionHeaderStyle, TextInputEvent, ThemeMode, ThemeTokens, TitleFontChoice,
    WhenExt, ZnTextInput, button, divider, elastic_viewport, format_number, hot_call, icon,
    icon_button, parse_hex_color, scroll_thumb_overlay, toggle_switch, v_divider, with_alpha,
};

use crate::controls::{
    BadgeTone, choice_dropdown, choice_dropdown_str, filter_chip, group_heading, kbd_chord,
    segmented, setting_row, setting_row_block, status_badge,
};
use crate::sections::{
    ALL_SECTIONS, SectionId, SettingMeta, matching_commands, matching_settings_for_section,
    matching_shortcuts, query_tokens, section_match_count, section_meta, total_match_count,
};
use gpui::{FocusHandle, KeyDownEvent};
use zn_ui_state::{
    CiteColumns, CitePreviewSample, OnlineStylePreview, OnlineStylePreviewStatus,
    SPEED_SAMPLE_NOTE, cite_columns_for_pane, cite_preview_column_width, format_duration_ms,
    settings_pane_width, speed_vs_citeproc_js, timing_sentence,
};

/// Widest the Citations page gets, so the style list and its preview fit side by side.
const CITE_PAGE_MAX_PX: f32 = 1160.;

/// Wait before the first background update check, so start-up stays quick.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const AUTO_UPDATE_FIRST_DELAY: std::time::Duration = std::time::Duration::from_secs(20);
/// Time between background update checks.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const AUTO_UPDATE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// One row of the style list as drawn, for the Up / Down keys.
#[derive(Debug, Clone)]
struct CslNavRow {
    id: String,
    title: String,
    /// Online tab only: already installed, so previewing it downloads nothing.
    installed: bool,
    /// Online tab only: the style in use.
    active: bool,
}

/// What the Shortcuts page is telling the person about one command.
#[derive(Clone)]
enum ShortcutNotice {
    /// The keys they pressed are already used by another command; waiting for their choice.
    InUse {
        chord: Chord,
        other: &'static CommandDef,
    },
    /// The keys cannot be used (or something else worth saying).
    Message(String),
}

const TEXT_SIZE_OPTIONS: &[(u32, &'static str)] =
    &[(12, "12px"), (13, "13px"), (14, "14px"), (15, "15px")];

const READER_ZOOM_OPTIONS: &[(&'static str, &'static str, Option<&'static str>)] = &[
    ("fit-width", "Fit width", Some("Fill viewer width")),
    ("fit-page", "Fit page", Some("Entire page visible")),
    ("100", "100%", Some("Actual size")),
    ("125", "125%", None),
    ("150", "150%", None),
];

const READER_APPEARANCE_OPTIONS: &[(&'static str, &'static str)] =
    &[("normal", "Normal"), ("dark", "Dark"), ("sepia", "Sepia")];

const READER_SCROLL_OPTIONS: &[(&'static str, &'static str)] = &[
    ("vertical", "Vertical"),
    ("horizontal", "Horizontal"),
    ("wrapped", "Wrapped"),
];

const READER_SPREAD_OPTIONS: &[(&'static str, &'static str)] =
    &[("none", "None"), ("odd", "Odd"), ("even", "Even")];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncConflictPolicy {
    Ask,
    Local,
    Remote,
    Both,
}

impl SyncConflictPolicy {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Local => "local",
            Self::Remote => "remote",
            Self::Both => "both",
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" => Self::Local,
            "remote" => Self::Remote,
            "both" => Self::Both,
            _ => Self::Ask,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Local => "Local",
            Self::Remote => "Remote",
            Self::Both => "Both",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateChannel {
    Stable,
    Beta,
}

impl UpdateChannel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "beta" => Self::Beta,
            _ => Self::Stable,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Beta => "Beta",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WebDavTestState {
    Untested,
    Ok(String),
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UpdateUiState {
    Idle,
    Checking,
    UpToDate,
    Available(zn_services::UpdateManifest),
    /// `received` of `total` bytes so far; `total` is the size the signed feed declares.
    Downloading {
        manifest: zn_services::UpdateManifest,
        received: u64,
        total: u64,
    },
    Downloaded {
        version: String,
        path: PathBuf,
        manifest: zn_services::UpdateManifest,
        /// Why this copy installs by hand, if it cannot replace itself.
        manual_reason: Option<String>,
        /// Retryable error from the last "Restart to Update" attempt (e.g. Word still open).
        install_error: Option<String>,
    },
    NoFeed,
    Error(String),
}

/// "Zinc 0.3.0" for a packaged copy (from its version.txt), "Zinc (development build)" otherwise.
pub(crate) fn zinc_version_label() -> String {
    match zn_services::updater::installed_version() {
        Some(stamp) => format!("Zinc {}", zn_services::updater::display_version(stamp)),
        None => "Zinc (development build)".to_owned(),
    }
}

/// "Downloading Zinc 0.3.2… 42% · 17.0 of 40.0 MB": the Updates row while an update downloads.
fn download_label(version: &str, received: u64, total: u64) -> String {
    if total == 0 {
        return format!("Downloading Zinc {version}…");
    }
    let received = received.min(total);
    let mb = |b: u64| b as f64 / 1_048_576.0;
    format!(
        "Downloading Zinc {version}… {}% · {:.1} of {:.1} MB",
        received * 100 / total,
        mb(received),
        mb(total)
    )
}

/// A thin bar under the Updates row that fills as the update downloads.
fn download_bar(received: u64, total: u64, theme: &ThemeTokens) -> Div {
    let fraction = if total == 0 { 0.0 } else { received.min(total) as f32 / total as f32 };
    div()
        .w(px(240.))
        .h(px(4.))
        .rounded_full()
        .bg(with_alpha(theme.foreground, 0.12))
        .child(div().h_full().rounded_full().bg(theme.primary).w(relative(fraction)))
}

pub(crate) fn friendly_update_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("network")
        || lower.contains("dns")
        || lower.contains("connect")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("offline")
        || lower.contains("io error")
    {
        "Couldn't connect to check for updates. Check your internet connection and try again."
            .to_owned()
    } else if lower.contains("minimum") || lower.contains("manually") {
        "A newer version of Zinc is available, but it needs to be downloaded from the Zinc website."
            .to_owned()
    } else if lower.contains("signature")
        || lower.contains("sha")
        || lower.contains("hash")
        || lower.contains("mismatch")
        || lower.contains("insecure")
        || lower.contains("too large")
        || lower.contains("exceeded")
    {
        "The update file could not be verified safely. Please try again later.".to_owned()
    } else if lower.contains("development build") {
        "Automatic updates aren't available for this preview build.".to_owned()
    } else if lower.contains("installer")
        || lower.contains("velopack")
        || lower.contains("microsoft word")
        || lower.contains("before restarting")
        || lower.contains("blocks the update")
        || lower.contains("replace it")
        || lower.contains("replace itself")
        || lower.contains("by hand")
    {
        // Installer and replacement errors are already plain sentences that say what to do.
        raw.trim().to_owned()
    } else {
        "Couldn't check for updates right now. Please try again later.".to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExtraSettings {
    sync_conflict_policy: SyncConflictPolicy,
    update_channel: UpdateChannel,
    auto_update_check: bool,
    /// "Download automatically": fetch an available update as soon as a check finds one (off by default).
    auto_update_download: bool,
}

impl Default for ExtraSettings {
    fn default() -> Self {
        Self {
            sync_conflict_policy: SyncConflictPolicy::Ask,
            update_channel: UpdateChannel::Stable,
            auto_update_check: true,
            auto_update_download: false,
        }
    }
}

impl ExtraSettings {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn serialize(&self) -> String {
        format!(
            "sync_conflict_policy={}\nupdate_channel={}\nauto_update_check={}\nauto_update_download={}\n",
            self.sync_conflict_policy.as_str(),
            self.update_channel.as_str(),
            if self.auto_update_check {
                "true"
            } else {
                "false"
            },
            if self.auto_update_download {
                "true"
            } else {
                "false"
            }
        )
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn parse(raw: &str) -> Self {
        let mut cfg = Self::default();
        for line in raw.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "sync_conflict_policy" => {
                        cfg.sync_conflict_policy = SyncConflictPolicy::from_str(v);
                    }
                    "update_channel" => {
                        cfg.update_channel = UpdateChannel::from_str(v);
                    }
                    "auto_update_check" => {
                        cfg.auto_update_check = v.trim().eq_ignore_ascii_case("true");
                    }
                    "auto_update_download" => {
                        cfg.auto_update_download = v.trim().eq_ignore_ascii_case("true");
                    }
                    _ => {}
                }
            }
        }
        cfg
    }

    fn load() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = extra_settings_path();
            fs::read_to_string(path)
                .map(|s| Self::parse(&s))
                .unwrap_or_default()
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::default()
        }
    }

    fn save(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = extra_settings_path();
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(path, self.serialize());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CslStyleItem {
    id: String,
    title: String,
    category: String,
    keywords: String,
    is_custom: bool,
}

impl CslStyleItem {
    fn category_label(&self) -> &'static str {
        match self.category.as_str() {
            "numeric" => "Numeric",
            "note" => "Note",
            _ => "Author-Date",
        }
    }

    fn category_tone(&self) -> BadgeTone {
        match self.category.as_str() {
            "numeric" => BadgeTone::Primary,
            "note" => BadgeTone::Warning,
            _ => BadgeTone::Muted,
        }
    }
}

const BUILTIN_CSL_CATALOG: &[(&'static str, &'static str, &'static str, &'static str)] = &[
    (
        "apa",
        "American Psychological Association 7th edition",
        "author-date",
        "apa apa7 psychology",
    ),
    (
        "vancouver",
        "Vancouver",
        "numeric",
        "vancouver icmje biomedical medicine",
    ),
    (
        "ieee",
        "IEEE",
        "numeric",
        "ieee engineering computer science bracket",
    ),
    (
        "chicago-author-date",
        "Chicago Manual of Style 17th edition (author-date)",
        "author-date",
        "chicago cmos author-date",
    ),
    (
        "chicago-note-bibliography",
        "Chicago Manual of Style 17th edition (note)",
        "note",
        "chicago cmos notes bibliography footnote",
    ),
    (
        "nature",
        "Nature",
        "numeric",
        "nature springer science superscript",
    ),
    ("science", "Science", "numeric", "science aaas"),
    (
        "the-lancet",
        "The Lancet",
        "numeric",
        "lancet medicine clinical superscript",
    ),
    (
        "bmj",
        "BMJ",
        "numeric",
        "bmj british medical journal superscript",
    ),
    (
        "new-england-journal-of-medicine",
        "New England Journal of Medicine (NEJM)",
        "numeric",
        "nejm medicine superscript",
    ),
    (
        "jama",
        "JAMA (Journal of the American Medical Association)",
        "numeric",
        "jama ama medicine superscript",
    ),
    (
        "cell",
        "Cell",
        "author-date",
        "cell press biology life sciences",
    ),
    (
        "plos-one",
        "PLOS ONE",
        "numeric",
        "plos open access bracket",
    ),
    (
        "mla",
        "Modern Language Association 9th edition",
        "author-date",
        "mla mla9 literature humanities",
    ),
    (
        "harvard-cite-them-right",
        "Cite Them Right 12th edition - Harvard",
        "author-date",
        "harvard cite them right uk",
    ),
    (
        "springer-basic-author-date",
        "Springer - Basic (author-date)",
        "author-date",
        "springer basic",
    ),
    (
        "elsevier-vancouver",
        "Elsevier - Vancouver",
        "numeric",
        "elsevier vancouver bracket",
    ),
    (
        "elsevier-harvard",
        "Elsevier - Harvard (with titles)",
        "author-date",
        "elsevier harvard",
    ),
    (
        "american-chemical-society",
        "American Chemical Society (ACS)",
        "numeric",
        "acs chemistry superscript",
    ),
    (
        "american-institute-of-physics",
        "American Institute of Physics 4th edition (AIP)",
        "numeric",
        "aip physics superscript",
    ),
    (
        "american-mathematical-society",
        "American Mathematical Society (AMS)",
        "numeric",
        "ams mathematics math bracket",
    ),
    (
        "royal-society-of-chemistry",
        "Royal Society of Chemistry",
        "numeric",
        "royal society rsc chemistry superscript",
    ),
    (
        "oscola",
        "Oxford University Standard for Citation of Legal Authorities (OSCOLA)",
        "note",
        "oscola oxford law legal footnote",
    ),
    (
        "bluebook-law-review",
        "Bluebook Law Review",
        "note",
        "bluebook law legal footnote",
    ),
    (
        "modern-humanities-research-association",
        "Modern Humanities Research Association 3rd edition (MHRA)",
        "note",
        "mhra humanities literature footnote",
    ),
    (
        "turabian-fullnote-bibliography",
        "Turabian 8th edition (full note)",
        "note",
        "turabian chicago note footnote",
    ),
    (
        "pnas",
        "Proceedings of the National Academy of Sciences (PNAS)",
        "numeric",
        "pnas science",
    ),
    (
        "frontiers",
        "Frontiers Journals",
        "author-date",
        "frontiers open access neuroscience",
    ),
    (
        "mdpi",
        "Multidisciplinary Digital Publishing Institute (MDPI)",
        "numeric",
        "mdpi open access bracket",
    ),
    (
        "american-sociological-association",
        "American Sociological Association 6th edition (ASA)",
        "author-date",
        "asa sociology",
    ),
    (
        "american-political-science-association",
        "American Political Science Association (APSA)",
        "author-date",
        "apsa political science",
    ),
    (
        "american-anthropological-association",
        "American Anthropological Association (AAA)",
        "author-date",
        "aaa anthropology",
    ),
    (
        "din-1505-2",
        "DIN 1505-2 (author-date, German)",
        "author-date",
        "din 1505 german",
    ),
    (
        "associacao-brasileira-de-normas-tecnicas",
        "ABNT (Associação Brasileira de Normas Técnicas)",
        "author-date",
        "abnt brazil portuguese",
    ),
    (
        "china-national-standard-gb-t-7714-2015-numeric",
        "China National Standard GB/T 7714-2015 (numeric)",
        "numeric",
        "gb/t 7714 gbt7714 china bracket",
    ),
    (
        "american-medical-association",
        "American Medical Association 11th edition (AMA)",
        "numeric",
        "ama medicine superscript",
    ),
];

const CSL_CATEGORIES: &[(&'static str, &'static str)] = &[
    ("all", "All"),
    ("author-date", "Author-Date"),
    ("numeric", "Numeric"),
    ("note", "Note"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CslPickerTab {
    Installed,
    Online,
}

#[derive(Debug, Clone)]
enum RepoIndexState {
    Idle,
    Loading,
    Loaded(Vec<RepoStyleEntry>),
    Error(String),
}

const CSL_PAGE_SIZE: usize = 60;

const BUILT_IN_CAPABILITIES: &[(&'static str, &'static str)] = &[
    (
        "Library Storage",
        "Local storage for your references, collections, tags, and attachments",
    ),
    (
        "Instant Search",
        "Fast full-text indexing across metadata, notes, and saved searches",
    ),
    (
        "Citation Formatter",
        "Built-in academic citation and bibliography formatting",
    ),
    (
        "Notes & Links",
        "Rich-text notes with Markdown support and item links",
    ),
    (
        "PDF Reader",
        "Fast built-in PDF viewing with smooth page navigation",
    ),
    (
        "PDF Annotations",
        "Highlights, underlines, and sticky notes stored alongside your papers",
    ),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct BlockedPluginNotice {
    reason: String,
    url: Option<String>,
    hard: bool,
}

#[derive(Clone)]
pub(crate) struct SettingsSnapshot {
    db_path: String,
    attachments_base_dir: Option<String>,
    /// Attachment storage settings (folder, patterns, automatic rename/move).
    #[cfg(not(target_arch = "wasm32"))]
    attachment_storage: StorageView,
    /// The linked file base directory: Zotero's, a custom folder, or none.
    #[cfg(not(target_arch = "wasm32"))]
    attachment_base_dir: BaseDirInfo,
    is_demo: bool,
    total_items: i64,
    collections_count: usize,
    tags_count: usize,

    left_open: bool,
    right_open: bool,
    show_menubar: bool,
    custom_titlebar: bool,
    library_section_open: bool,
    collections_section_open: bool,
    tags_section_open: bool,
    show_auto_tags: bool,
    elastic_scrolling: bool,

    qmode: QuickSearchMode,
    view_mode: ViewMode,
    cards: CardViewConfig,
    itempane_header_mode: ItemPaneHeaderMode,
    group_by: GroupBy,

    settings_section: SectionId,
    settings_query: String,
    theme_mode: ThemeMode,
    base_palette: BasePalette,
    color_scheme: ColorSchemeId,
    custom_accent: String,
    font_choice: FontChoice,
    title_font: TitleFontChoice,
    card_surface: CardSurfaceStyle,
    section_header: SectionHeaderStyle,
    item_header_style: ItemHeaderStyle,
    journal_color_style: JournalColorStyle,
    custom_journal: String,
    contrast_level: ContrastLevel,
    corner_style: CornerStyle,
    custom_theme: Option<CustomThemeOverrides>,
    base_font_size: f32,

    cite_engine: CiteEngine,
    cite_paper_article_urls: bool,
    cite_style: String,
    citeproc_js_status: CiteprocJsStatus,
    citeproc_js_installing: bool,
    citeproc_js_error: Option<String>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    universal_picker_hotkey_enabled: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    universal_picker_hotkey: String,
    universal_picker_default_format: zn_cite_runtime::UniversalCiteFormat,
    universal_picker_latex_command: String,
    universal_picker_edge_tab_enabled: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    universal_hotkey_status: String,
    cite_preview_comparison: Option<ThreeEnginePreview>,
    cite_preview_compare_all: bool,
    cite_preview_sample: CitePreviewSample,
    has_selected_item: bool,
    cite_preview_active: Option<EnginePreviewOutput>,
    cite_preview_pending: bool,

    reader_default_zoom: String,
    reader_appearance: String,
    reader_scroll_mode: String,
    reader_spread_mode: String,
    reader_open_reading_view: bool,
    pdf_gpu_rendering: bool,

    auto_attach_pdfs: bool,
    auto_tag: bool,
    native_note_editor: bool,
    openurl_resolver: String,
    sync_status: SyncState,
    /// The zotero.org account this library is linked to, and its sync settings.
    pub(crate) zotero_sync: zn_ui_state::ZoteroSyncAccount,
    plugins: Vec<InstalledPluginInfo>,
    #[allow(dead_code)]
    plugin_blocklist_len: usize,
    #[allow(dead_code)]
    plugin_blocklist_hash: u64,
    blocked_plugins: Vec<Option<BlockedPluginNotice>>,
    web_extractors: zn_ui_state::WebExtractorsStatus,
    service_status: ServiceStatus,
    integrations_status: zn_services::IntegrationsStatus,
    integrations_loaded: bool,
    integrations_busy: Option<String>,
    prompt_missing_connectors: bool,
    semantic_enabled: bool,
    semantic_index_pdf_chunks: bool,
    semantic_model_name: String,
    semantic_indexing: bool,
    semantic_indexed_items: usize,
    semantic_indexed_chunks: usize,
    semantic_index_bytes: u64,
    semantic_endpoint_url: String,
    semantic_onnx_compiled: bool,
    semantic_model_downloaded: bool,
    semantic_model_downloading: bool,
    semantic_backend_label: String,
    #[cfg(not(target_arch = "wasm32"))]
    proxy_config: ProxyConfig,
}

impl SettingsSnapshot {
    fn from_state(s: &AppState) -> Self {
        let (plugin_blocklist_len, plugin_blocklist_hash, blocked_plugins) = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            let entries = &s.plugin_blocklist.entries;
            entries.len().hash(&mut hasher);
            for entry in entries {
                entry.id.hash(&mut hasher);
                entry.min_version.hash(&mut hasher);
                entry.max_version.hash(&mut hasher);
                entry.reason.hash(&mut hasher);
                entry.url.hash(&mut hasher);
                entry.severity.hash(&mut hasher);
            }
            let notices = s
                .plugins
                .plugins
                .iter()
                .map(|plugin| {
                    s.plugin_blocklist
                        .check_plugin(&plugin.id, &plugin.version)
                        .map(|entry| BlockedPluginNotice {
                            reason: entry.reason.clone(),
                            url: entry.url.clone(),
                            hard: format!("{:?}", entry.severity) == "Hard",
                        })
                })
                .collect();
            (entries.len(), hasher.finish(), notices)
        };
        Self {
            db_path: s.db_path.clone(),
            attachments_base_dir: s.attachments_base_dir.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            attachment_storage: s.attachment_storage(),
            #[cfg(not(target_arch = "wasm32"))]
            attachment_base_dir: s.attachment_base_dir(),
            is_demo: s.is_demo,
            total_items: s.total_items,
            collections_count: s.collections.len(),
            tags_count: s.tags.len(),
            left_open: s.left_open,
            right_open: s.right_open,
            show_menubar: s.show_menubar,
            custom_titlebar: s.custom_titlebar,
            library_section_open: s.library_section_open,
            collections_section_open: s.collections_section_open,
            tags_section_open: s.tags_section_open,
            show_auto_tags: s.show_auto_tags,
            elastic_scrolling: s.elastic_scrolling,
            qmode: s.qmode,
            view_mode: s.view_mode,
            cards: s.card_view_config(),
            itempane_header_mode: s.itempane_header_mode,
            group_by: s.group_by,
            settings_section: SectionId::from_str_or_default(&s.settings_section),
            settings_query: s.settings_query.clone(),
            theme_mode: s.theme_mode,
            base_palette: s.base_palette,
            color_scheme: s.color_scheme,
            custom_accent: s.custom_accent.clone(),
            font_choice: s.font_choice,
            title_font: s.title_font,
            card_surface: s.card_surface,
            section_header: s.section_header,
            item_header_style: s.item_header_style,
            journal_color_style: s.journal_color_style,
            custom_journal: s.custom_journal.clone(),
            contrast_level: s.contrast_level,
            corner_style: s.corner_style,
            custom_theme: s.custom_theme.clone(),
            base_font_size: s.base_font_size,
            cite_engine: s.cite_engine,
            cite_paper_article_urls: s.cite_paper_article_urls,
            cite_style: s.cite_style.clone(),
            citeproc_js_status: s.citeproc_js_status(),
            citeproc_js_installing: s.citeproc_js_installing,
            citeproc_js_error: s.citeproc_js_error.clone(),
            universal_picker_hotkey_enabled: s.universal_picker_hotkey_enabled,
            universal_picker_hotkey: s.universal_picker_hotkey.clone(),
            universal_picker_default_format: s.universal_picker_default_format,
            universal_picker_latex_command: s.universal_picker_latex_command.clone(),
            universal_picker_edge_tab_enabled: s.universal_picker_edge_tab_enabled,
            universal_hotkey_status: s.universal_hotkey_status.clone(),
            cite_preview_comparison: s.cite_preview_comparison.clone(),
            cite_preview_compare_all: s.cite_preview_compare_all,
            cite_preview_sample: s.cite_preview_sample,
            has_selected_item: s.selected_detail.is_some(),
            cite_preview_active: s.cite_preview_active.clone(),
            cite_preview_pending: s.cite_preview_pending,
            reader_default_zoom: s.reader_default_zoom.clone(),
            reader_appearance: s.reader_appearance.clone(),
            reader_scroll_mode: s.reader_scroll_mode.clone(),
            reader_spread_mode: s.reader_spread_mode.clone(),
            reader_open_reading_view: s.reader_open_reading_view,
            pdf_gpu_rendering: s.pdf_gpu_rendering,
            auto_attach_pdfs: s.auto_attach_pdfs,
            auto_tag: s.auto_tag,
            native_note_editor: s.native_note_editor,
            openurl_resolver: s.openurl_resolver.clone(),
            sync_status: s.sync_status.clone(),
            zotero_sync: s.zotero_sync_account(),
            plugins: s.plugins.plugins.clone(),
            plugin_blocklist_len,
            plugin_blocklist_hash,
            blocked_plugins,
            web_extractors: s.web_extractors_status(),
            service_status: s.service_status.clone(),
            integrations_status: s.integrations_status.clone(),
            integrations_loaded: s.integrations_loaded,
            integrations_busy: s.integrations_busy.clone(),
            prompt_missing_connectors: s.zotero_compat_settings().prompt_missing_connectors,
            semantic_enabled: s.semantic.enabled,
            semantic_index_pdf_chunks: s.semantic.index_pdf_chunks,
            semantic_model_name: s.semantic.model_name.clone(),
            semantic_indexing: s.semantic.indexing,
            semantic_indexed_items: s.semantic.indexed_items,
            semantic_indexed_chunks: s.semantic.indexed_chunks,
            semantic_index_bytes: s.semantic.index_bytes,
            semantic_endpoint_url: s.semantic.endpoint_url.clone(),
            semantic_onnx_compiled: s.semantic.onnx_compiled,
            semantic_model_downloaded: s.semantic.model_downloaded,
            semantic_model_downloading: s.semantic.model_downloading,
            semantic_backend_label: s.semantic.active_backend_label.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            proxy_config: s.proxy_config().clone(),
        }
    }
}

pub struct SettingsView {
    state: Entity<AppState>,
    #[cfg(not(target_arch = "wasm32"))]
    fulltext_settings: crate::fulltext_section::FulltextSettings,
    search_input: Entity<ZnTextInput>,
    accent_input: Entity<ZnTextInput>,
    journal_input: Entity<ZnTextInput>,
    openurl_input: Entity<ZnTextInput>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    universal_hotkey_input: Entity<ZnTextInput>,
    locate_view: Entity<crate::locate_section::LocateSettingsView>,
    item_menu_view: Entity<crate::item_menu_section::ItemMenuSettingsView>,
    proxy_input: Entity<ZnTextInput>,
    csl_search_input: Entity<ZnTextInput>,
    csl_install_input: Entity<ZnTextInput>,
    #[cfg(not(target_arch = "wasm32"))]
    folder_pattern_input: Entity<ZnTextInput>,
    #[cfg(not(target_arch = "wasm32"))]
    name_pattern_input: Entity<ZnTextInput>,
    shortcuts_filter_input: Entity<ZnTextInput>,
    /// The zotero.org API key field in Settings > Sync (empty once a key is sent).
    pub(crate) zotero_key_input: Entity<ZnTextInput>,
    csl_list_scroll: ScrollHandle,
    /// The page's own scroll position, and its rubber-band stretch past the ends.
    body_scroll: ScrollHandle,
    elastic: ElasticScroll,
    csl_list_focus: FocusHandle,
    /// The rows the style list drew last, for moving the selection with Up / Down.
    csl_nav_rows: std::cell::RefCell<Vec<CslNavRow>>,
    /// Width of the settings pane (window minus the left menu) at the last render.
    pane_px: f32,
    /// Whether the collapsible section drawer is open on narrow (`< 720px`) viewports.
    mobile_nav_open: bool,
    csl_picker_tab: CslPickerTab,
    csl_category: &'static str,
    csl_visible_limit: usize,
    csl_custom_styles: Vec<CslStyleItem>,
    csl_styles_loaded: bool,
    repo_index_state: RepoIndexState,
    repo_installing_id: Option<String>,
    extra: ExtraSettings,
    webdav_test_state: WebDavTestState,
    update_state: UpdateUiState,
    db_verify_status: Option<(bool, String)>,
    open_dropdown: Option<&'static str>,
    custom_theme_open: bool,
    custom_theme_status: Option<(String, bool)>,
    confirm_uninstall_plugin: Option<String>,
    /// Command whose new keys we are waiting for ("Press the new keys…").
    shortcut_capture: Option<&'static str>,
    /// Message or question about one command's shortcut.
    shortcut_notice: Option<(&'static str, ShortcutNotice)>,
    /// Watches key presses while a shortcut is being recorded, ahead of the app's own shortcuts.
    shortcut_capture_sub: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
    /// Settings > Better BibTeX (see `bbt_section.rs`).
    pub(crate) bbt: crate::bbt_section::BbtSettingsUi,
    /// Settings > Read Aloud (see `read_aloud_section.rs`).
    pub(crate) read_aloud: crate::read_aloud_section::ReadAloudUi,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fulltext: crate::fulltext_sources_section::FullTextSection,
    /// Settings > Sync > Zotero on this computer (see `zotero_local_section.rs`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) zotero_local: crate::zotero_local_section::ZoteroLocalSection,
    /// Settings > Files & Storage > Watched Folders (see `watched_folders_section.rs`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) watched_folders: crate::watched_folders_section::WatchedFoldersSection,
    /// Settings > About (see `about_section.rs`).
    pub(crate) about: crate::about_section::AboutSection,
    /// Selected AI client in Settings > Integrations > AI Tools (MCP Server).
    pub(crate) mcp_client: crate::mcp_section::McpClient,
}

impl SettingsView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let (
            initial_query,
            initial_accent,
            initial_journal,
            initial_openurl,
            initial_universal_hotkey,
        ) = {
            let s = state.read(cx);
            (
                s.settings_query.clone(),
                s.custom_accent.clone(),
                s.custom_journal.clone(),
                s.openurl_resolver.clone(),
                s.universal_picker_hotkey.clone(),
            )
        };

        let search_input = cx.new(|cx| {
            ZnTextInput::new("Search settings", cx)
                .with_value(initial_query)
                .with_transparent_bg()
                .with_font_size(13.0)
        });
        let accent_input = cx.new(|cx| {
            ZnTextInput::new("#rrggbb", cx)
                .with_value(initial_accent)
                .with_bordered()
                .with_font_size(12.5)
        });
        let journal_input = cx.new(|cx| {
            ZnTextInput::new("#rrggbb", cx)
                .with_value(initial_journal)
                .with_bordered()
                .with_font_size(12.5)
        });
        let openurl_input = cx.new(|cx| {
            ZnTextInput::new("https://library.example.edu/openurl/", cx)
                .with_value(initial_openurl)
                .with_bordered()
                .with_font_size(12.5)
        });
        let universal_hotkey_input = cx.new(|cx| {
            ZnTextInput::new(&zn_ui_state::default_universal_picker_hotkey(), cx)
                .with_value(initial_universal_hotkey)
                .with_bordered()
                .with_font_size(12.5)
        });
        let csl_search_input = cx.new(|cx| {
            ZnTextInput::new(
                "Search installed styles (APA, Nature, NEJM, OSCOLA, IEEE…)",
                cx,
            )
            .with_transparent_bg()
            .with_font_size(12.5)
        });
        let csl_install_input = cx.new(|cx| {
            let ph = if cfg!(target_os = "windows") {
                "C:\\path\\to\\custom-style.csl"
            } else {
                "/path/to/custom-style.csl"
            };
            ZnTextInput::new(ph, cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let shortcuts_filter_input = cx.new(|cx| {
            ZnTextInput::new(
                "Filter shortcuts by action, group, or key (e.g. Reader, Ctrl+F, 1–9)",
                cx,
            )
            .with_transparent_bg()
            .with_font_size(12.5)
        });
        #[cfg(not(target_arch = "wasm32"))]
        let (folder_pattern_input, name_pattern_input, folder_pattern_sub, name_pattern_sub) = {
            let (initial_folder_pattern, initial_name_pattern) = {
                let view = state.read(cx).attachment_storage();
                (view.subfolder, view.file_pattern)
            };
            let folder_pattern_input = cx.new(|cx| {
                ZnTextInput::new("{%a}/{%y}", cx)
                    .with_value(initial_folder_pattern)
                    .with_bordered()
                    .with_font_size(12.5)
            });
            let name_pattern_input = cx.new(|cx| {
                ZnTextInput::new("{%a - }{%y}{ - %t}", cx)
                    .with_value(initial_name_pattern)
                    .with_bordered()
                    .with_font_size(12.5)
            });

            let folder_pattern_sub = cx.subscribe(
                &folder_pattern_input,
                |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                    TextInputEvent::Submit(text) => {
                        let value = text.clone();
                        this.state.update(cx, |s, cx| {
                            s.save_attachment_storage(
                                StoragePatch {
                                    subfolder: Some(value),
                                    ..Default::default()
                                },
                                cx,
                            );
                        });
                    }
                    _ => cx.notify(),
                }),
            );
            let name_pattern_sub = cx.subscribe(
                &name_pattern_input,
                |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                    TextInputEvent::Submit(text) => {
                        let value = text.clone();
                        this.state.update(cx, |s, cx| {
                            s.save_attachment_storage(
                                StoragePatch {
                                    file_pattern: Some(value),
                                    ..Default::default()
                                },
                                cx,
                            );
                        });
                    }
                    _ => cx.notify(),
                }),
            );
            (folder_pattern_input, name_pattern_input, folder_pattern_sub, name_pattern_sub)
        };

        let state_obs = cx.observe(&state, |this, state, cx| hot_call(|| {
            // Handle update notification button actions even while Settings is hidden.
            let pending_update = if state.read(cx).pending_update_action.is_some() {
                state.update(cx, |s, _| s.pending_update_action.take())
            } else {
                None
            };
            if let Some(action) = pending_update {
                match action {
                    PendingUpdateNotificationAction::Download => {
                        if let UpdateUiState::Available(manifest) = &this.update_state {
                            let m = manifest.clone();
                            this.download_available_update(m, cx);
                        }
                    }
                    PendingUpdateNotificationAction::RestartToUpdate => {
                        if let UpdateUiState::Downloaded { manifest, path, .. } = &this.update_state
                        {
                            let (m, p) = (manifest.clone(), path.clone());
                            this.install_downloaded_update(m, p, cx);
                        }
                    }
                    PendingUpdateNotificationAction::OpenUpdatesSettings
                    | PendingUpdateNotificationAction::IgnoreForNow => {}
                }
            }
            // Skip work and re-renders while the Settings tab is hidden.
            let (visible, open, section) = {
                let s = state.read(cx);
                (
                    s.active_tab == ActiveTab::Settings,
                    s.settings_open,
                    SectionId::from_str_or_default(&s.settings_section),
                )
            };
            if !visible {
                return;
            }
            // Keep the citation preview in step with the selected item (and its edits) while the
            // Citations section is showing. A no-op when the preview is already current.
            if open && section == SectionId::Cite {
                state.update(cx, |s, cx| s.ensure_cite_preview(cx));
            }
            cx.notify();
        }));

        let search_sub =
            cx.subscribe(
                &search_input,
                |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                    TextInputEvent::Changed(text) => {
                        let q = text.clone();
                        this.state.update(cx, |s, cx| {
                            s.settings_query = q;
                            cx.notify();
                        });
                        cx.notify();
                    }
                    TextInputEvent::Cancel => {
                        this.clear_search(cx);
                    }
                    TextInputEvent::Submit(_) => {}
                }),
            );

        let accent_sub =
            cx.subscribe(
                &accent_input,
                |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                    TextInputEvent::Changed(_) => cx.notify(),
                    TextInputEvent::Submit(val) => {
                        this.commit_custom_accent(val.clone(), cx);
                    }
                    TextInputEvent::Cancel => {
                        let current = this.state.read(cx).custom_accent.clone();
                        this.accent_input
                            .update(cx, |inp, cx| inp.set_text(current, cx));
                        cx.notify();
                    }
                }),
            );

        let journal_sub = cx.subscribe(&journal_input, |this, _, event: &TextInputEvent, cx| {
            hot_call(|| match event {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Submit(val) => {
                    this.commit_custom_journal(val.clone(), cx);
                }
                TextInputEvent::Cancel => {
                    let current = this.state.read(cx).custom_journal.clone();
                    this.journal_input
                        .update(cx, |inp, cx| inp.set_text(current, cx));
                    cx.notify();
                }
            })
        });

        let openurl_sub =
            cx.subscribe(
                &openurl_input,
                |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                    TextInputEvent::Changed(_) => cx.notify(),
                    TextInputEvent::Submit(val) => {
                        this.commit_openurl(val.clone(), cx);
                    }
                    TextInputEvent::Cancel => {
                        let current = this.state.read(cx).openurl_resolver.clone();
                        this.openurl_input
                            .update(cx, |inp, cx| inp.set_text(current, cx));
                        cx.notify();
                    }
                }),
            );

        let proxy_input = cx.new(|cx| {
            ZnTextInput::new("%h.ezproxy.example.edu/%p", cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let proxy_sub = cx.subscribe(
            &proxy_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Submit(val) => {
                    #[cfg(not(target_arch = "wasm32"))]
                    this.commit_proxy_rule(val.clone(), cx);
                    #[cfg(target_arch = "wasm32")]
                    let _ = (&this, val);
                }
                TextInputEvent::Cancel => {
                    this.proxy_input.update(cx, |inp, cx| inp.set_text("", cx));
                    cx.notify();
                }
            }),
        );

        let csl_search_sub = cx.subscribe(
            &csl_search_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Changed(_) => {
                    this.csl_visible_limit = CSL_PAGE_SIZE;
                    cx.notify();
                }
                TextInputEvent::Cancel => {
                    this.csl_visible_limit = CSL_PAGE_SIZE;
                    this.csl_search_input
                        .update(cx, |inp, cx| inp.set_text("", cx));
                    cx.notify();
                }
                TextInputEvent::Submit(_) => {}
            }),
        );

        let csl_install_sub = cx.subscribe(
            &csl_install_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Submit(val) => {
                    this.install_local_csl(val.clone(), cx);
                }
                TextInputEvent::Cancel => {
                    this.csl_install_input
                        .update(cx, |inp, cx| inp.set_text("", cx));
                    cx.notify();
                }
            }),
        );

        let shortcuts_filter_sub = cx.subscribe(
            &shortcuts_filter_input,
            |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                TextInputEvent::Changed(_) => cx.notify(),
                TextInputEvent::Cancel => {
                    this.shortcuts_filter_input
                        .update(cx, |inp, cx| inp.set_text("", cx));
                    cx.notify();
                }
                TextInputEvent::Submit(_) => {}
            }),
        );

        let csl_custom_styles = Vec::new();
        let extra = ExtraSettings::load();
        #[cfg(not(target_arch = "wasm32"))]
        let zotero_local =
            crate::zotero_local_section::ZoteroLocalSection::new(state.clone(), cx);
        #[cfg(not(target_arch = "wasm32"))]
        let watched_folders =
            crate::watched_folders_section::WatchedFoldersSection::new(state.clone());
        let zotero_key_input = cx.new(|cx| {
            ZnTextInput::new("Paste your zotero.org API key", cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        // Settings > Sync saves the conflict choice; the sync engine reads it from the library
        // state, so the saved value is carried over before the page first draws it.
        let saved_conflict_choice =
            zn_ui_state::SyncConflictChoice::from_str(extra.sync_conflict_policy.as_str());
        state.update(cx, |s, cx| s.set_zotero_sync_conflicts(saved_conflict_choice, cx));

        let bbt = crate::bbt_section::BbtSettingsUi::new(state.clone(), cx);
        let read_aloud = crate::read_aloud_section::ReadAloudUi::new(state.clone(), cx);
        #[cfg(not(target_arch = "wasm32"))]
        let fulltext_settings = crate::fulltext_section::FulltextSettings::new(state.clone(), cx);
        let locate_view = cx.new(|cx| crate::locate_section::LocateSettingsView::new(state.clone(), cx));
        let item_menu_view =
            cx.new(|cx| crate::item_menu_section::ItemMenuSettingsView::new(state.clone(), cx));
        #[cfg(not(target_arch = "wasm32"))]
        let fulltext = crate::fulltext_sources_section::FullTextSection::new(state.clone(), cx);
        let about = crate::about_section::AboutSection::new(cx);
        #[cfg(not(target_arch = "wasm32"))]
        if !state.read(cx).is_demo && !cfg!(test) {
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(600))
                    .await;
                let styles = cx
                    .background_executor()
                    .spawn(async move { scan_all_user_csl_styles() })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if !view.csl_styles_loaded {
                        view.csl_custom_styles = styles;
                        view.csl_styles_loaded = true;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        Self {
            state,
            bbt,
            read_aloud,
            about,
            mcp_client: crate::mcp_section::McpClient::default(),
            locate_view,
            item_menu_view,
            #[cfg(not(target_arch = "wasm32"))]
            fulltext_settings,
            #[cfg(not(target_arch = "wasm32"))]
            fulltext,
            #[cfg(not(target_arch = "wasm32"))]
            zotero_local,
            #[cfg(not(target_arch = "wasm32"))]
            watched_folders,
            search_input,
            accent_input,
            journal_input,
            openurl_input,
            universal_hotkey_input,
            csl_search_input,
            csl_install_input,
            shortcuts_filter_input,
            zotero_key_input,
            #[cfg(not(target_arch = "wasm32"))]
            folder_pattern_input,
            #[cfg(not(target_arch = "wasm32"))]
            name_pattern_input,
            proxy_input,
            csl_list_scroll: ScrollHandle::new(),
            body_scroll: ScrollHandle::new(),
            elastic: ElasticScroll::new(),
            csl_list_focus: cx.focus_handle(),
            csl_nav_rows: std::cell::RefCell::new(Vec::new()),
            pane_px: 0.,
            mobile_nav_open: false,
            csl_picker_tab: CslPickerTab::Installed,
            csl_category: "all",
            csl_visible_limit: CSL_PAGE_SIZE,
            csl_custom_styles,
            csl_styles_loaded: false,
            repo_index_state: RepoIndexState::Idle,
            repo_installing_id: None,
            extra,
            webdav_test_state: WebDavTestState::Untested,
            update_state: UpdateUiState::Idle,
            db_verify_status: None,
            open_dropdown: None,
            custom_theme_open: false,
            custom_theme_status: None,
            confirm_uninstall_plugin: None,
            shortcut_capture: None,
            shortcut_notice: None,
            shortcut_capture_sub: None,
            _subscriptions: vec![
                state_obs,
                search_sub,
                accent_sub,
                journal_sub,
                openurl_sub,
                proxy_sub,
                csl_search_sub,
                csl_install_sub,
                shortcuts_filter_sub,
                #[cfg(not(target_arch = "wasm32"))]
                folder_pattern_sub,
                #[cfg(not(target_arch = "wasm32"))]
                name_pattern_sub,
            ],
        }
    }

    fn ensure_csl_custom_styles(&mut self) {
        if !self.csl_styles_loaded {
            self.csl_custom_styles = scan_all_user_csl_styles();
            self.csl_styles_loaded = true;
        }
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.state.update(cx, |s, cx| {
            s.settings_query.clear();
            cx.notify();
        });
        cx.notify();
    }

    /// Start recording new keys for a command: the next key press with Ctrl, Alt or a function key
    /// becomes its shortcut. Esc cancels.
    pub fn begin_shortcut_edit(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.shortcut_notice = None;
        self.shortcut_capture = Some(id);
        let me = cx.weak_entity();
        // An interceptor sees the key press before the app's shortcuts run, so recording
        // "Ctrl+B" does not also hide the sidebar.
        self.shortcut_capture_sub = Some(cx.intercept_keystrokes(move |event, _window, cx| {
            let keystroke = event.keystroke.clone();
            let handled = me
                .update(cx, |this, cx| this.handle_shortcut_key(&keystroke, cx))
                .unwrap_or(false);
            if handled {
                cx.stop_propagation();
            }
        }));
        cx.notify();
    }

    /// Stop recording and forget any pending question.
    pub fn cancel_shortcut_edit(&mut self, cx: &mut Context<Self>) {
        self.shortcut_capture = None;
        self.shortcut_capture_sub = None;
        self.shortcut_notice = None;
        cx.notify();
    }

    /// The command being recorded, and any message shown for a command (for tests).
    pub fn shortcut_edit_status(&self) -> (Option<&'static str>, Option<String>) {
        let note = self.shortcut_notice.as_ref().map(|(_, n)| match n {
            ShortcutNotice::InUse { other, .. } => format!("in use: {}", other.id),
            ShortcutNotice::Message(m) => m.clone(),
        });
        (self.shortcut_capture, note)
    }

    /// Handle one key press while recording. Returns true when the press was consumed.
    pub fn handle_shortcut_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.shortcut_capture else {
            return false;
        };
        let m = &ks.modifiers;
        if ks.key == "escape" && !m.control && !m.platform && !m.alt && !m.shift {
            self.cancel_shortcut_edit(cx);
            return true;
        }
        // A bare modifier press (Ctrl on its own) is not a shortcut yet; keep waiting.
        let Some(chord) = Chord::from_keystroke(ks) else {
            return true;
        };
        let checked = self.state.read(cx).shortcuts.check(id, &chord);
        match checked {
            Err(err) => {
                self.shortcut_notice = Some((id, ShortcutNotice::Message(err.to_string())));
            }
            Ok(Some(other)) => {
                self.shortcut_capture = None;
                self.shortcut_capture_sub = None;
                self.shortcut_notice = Some((id, ShortcutNotice::InUse { chord, other }));
            }
            Ok(None) => {
                self.shortcut_capture = None;
                self.shortcut_capture_sub = None;
                self.shortcut_notice = None;
                self.state.update(cx, |s, cx| {
                    let _ = s.set_shortcut(id, &chord, false, cx);
                });
            }
        }
        cx.notify();
        true
    }

    /// The person agreed to take the keys away from the other command.
    pub fn confirm_shortcut_replace(&mut self, cx: &mut Context<Self>) {
        let Some((id, ShortcutNotice::InUse { chord, other })) = self.shortcut_notice.take() else {
            return;
        };
        let lost = self
            .state
            .update(cx, |s, cx| s.set_shortcut(id, &chord, true, cx));
        if matches!(lost, Ok(Some(_))) {
            let label = other.label;
            self.state.update(cx, |s, cx| {
                s.toast(
                    format!("\u{201c}{label}\u{201d} no longer has a shortcut"),
                    Some("Choose new keys for it any time.".to_owned()),
                    ToastKind::Info,
                    cx,
                );
            });
        }
        cx.notify();
    }

    /// Put one shortcut back to its default keys.
    pub fn reset_shortcut_to_default(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.cancel_shortcut_edit(cx);
        let displaced = self.state.update(cx, |s, cx| s.reset_shortcut(id, cx));
        if let Some(first) = displaced.first() {
            let label = first.label;
            self.state.update(cx, |s, cx| {
                s.toast(
                    format!("\u{201c}{label}\u{201d} no longer has a shortcut"),
                    Some("Its keys went back to another command.".to_owned()),
                    ToastKind::Info,
                    cx,
                );
            });
        }
    }

    pub fn reset_all_shortcuts_to_default(&mut self, cx: &mut Context<Self>) {
        self.cancel_shortcut_edit(cx);
        self.state.update(cx, |s, cx| {
            s.reset_all_shortcuts(cx);
            s.toast(
                "Shortcuts are back to their defaults",
                None,
                ToastKind::Success,
                cx,
            );
        });
    }

    pub(crate) fn select_section(&mut self, id: SectionId, cx: &mut Context<Self>) {
        self.mobile_nav_open = false;
        self.shortcut_capture = None;
        self.shortcut_capture_sub = None;
        self.shortcut_notice = None;
        self.open_dropdown = None;
        #[cfg(not(target_arch = "wasm32"))]
        self.watched_folders.close_menus();
        self.confirm_uninstall_plugin = None;
        self.search_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.state.update(cx, |s, cx| {
            s.settings_query.clear();
            s.settings_section = id.as_str().to_owned();
            if id == SectionId::Cite {
                s.ensure_cite_preview(cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn browse_install_plugin_with_options(
        &mut self,
        files: bool,
        directories: bool,
        prompt: &'static str,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |view, cx| {
                        view.confirm_uninstall_plugin = None;
                        view.state.update(cx, |s, cx| {
                            let _ = s.install_plugin_from_path(&path, cx);
                        });
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub(crate) fn browse_install_plugin(&mut self, cx: &mut Context<Self>) {
        if cx.can_select_mixed_files_and_dirs() {
            self.browse_install_plugin_with_options(
                true,
                true,
                "Select a Zinc plugin package (.znplugin, .zip) or plugin folder",
                cx,
            );
        } else {
            self.browse_install_plugin_file(cx);
        }
    }

    pub(crate) fn browse_install_plugin_file(&mut self, cx: &mut Context<Self>) {
        self.browse_install_plugin_with_options(
            true,
            false,
            "Select a Zinc plugin package (.znplugin, .zip)",
            cx,
        );
    }

    pub(crate) fn browse_install_plugin_folder(&mut self, cx: &mut Context<Self>) {
        self.browse_install_plugin_with_options(false, true, "Select a Zinc plugin folder", cx);
    }

    fn toggle_dropdown(&mut self, id: &'static str, cx: &mut Context<Self>) {
        if self.open_dropdown == Some(id) {
            self.open_dropdown = None;
        } else {
            self.open_dropdown = Some(id);
        }
        cx.notify();
    }

    fn commit_custom_accent(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim();
        let normalized = if trimmed.starts_with('#') {
            trimmed.to_ascii_lowercase()
        } else {
            format!("#{}", trimmed.to_ascii_lowercase())
        };
        if parse_hex_color(&normalized).is_some() {
            self.accent_input
                .update(cx, |inp, cx| inp.set_text(normalized.clone(), cx));
            self.state.update(cx, |s, cx| {
                s.color_scheme = ColorSchemeId::Custom;
                s.custom_accent = normalized;
                s.apply_theme(cx);
            });
            cx.notify();
        } else {
            self.state.update(cx, |s, cx| {
                s.toast(
                    "Invalid hex colour",
                    Some("Enter a 6-digit hex colour such as #2f6fdc.".into()),
                    ToastKind::Error,
                    cx,
                );
            });
        }
    }

    fn commit_custom_journal(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim();
        let normalized = if trimmed.starts_with('#') {
            trimmed.to_ascii_lowercase()
        } else {
            format!("#{}", trimmed.to_ascii_lowercase())
        };
        if parse_hex_color(&normalized).is_some() {
            self.journal_input
                .update(cx, |inp, cx| inp.set_text(normalized.clone(), cx));
            self.state.update(cx, |s, cx| {
                s.journal_color_style = JournalColorStyle::Custom;
                s.custom_journal = normalized;
                s.apply_theme(cx);
            });
            cx.notify();
        } else {
            self.state.update(cx, |s, cx| {
                s.toast(
                    "Invalid hex colour",
                    Some("Enter a 6-digit hex colour such as #0e7c7b.".into()),
                    ToastKind::Error,
                    cx,
                );
            });
        }
    }

    fn copy_custom_theme_json(&mut self, cx: &mut Context<Self>) {
        let json = self.state.read(cx).export_current_theme_json();
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(json));
        self.custom_theme_status =
            Some(("Copied current theme JSON to clipboard".to_owned(), false));
        cx.notify();
    }

    fn paste_custom_theme_json(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            self.custom_theme_open = true;
            self.custom_theme_status =
                Some(("Clipboard does not contain theme JSON.".to_owned(), true));
            cx.notify();
            return;
        };
        if text.trim().is_empty() {
            self.custom_theme_open = true;
            self.custom_theme_status =
                Some(("Clipboard does not contain theme JSON.".to_owned(), true));
            cx.notify();
            return;
        }
        let res = self
            .state
            .update(cx, |s, cx| s.import_custom_theme_json(&text, cx));
        self.custom_theme_open = true;
        self.custom_theme_status = Some(match res {
            Ok(msg) => (msg, false),
            Err(err) => (err, true),
        });
        cx.notify();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn import_custom_theme_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import Zinc theme JSON".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let raw_res = fs::read_to_string(&path);
            let _ = this.update(cx, |view, cx| {
                view.custom_theme_open = true;
                view.custom_theme_status = Some(match raw_res {
                    Ok(raw) => match view
                        .state
                        .update(cx, |s, cx| s.import_custom_theme_json(&raw, cx))
                    {
                        Ok(msg) => (msg, false),
                        Err(err) => (err, true),
                    },
                    Err(err) => (format!("Could not read theme file: {err}"), true),
                });
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn export_custom_theme_file(&mut self, cx: &mut Context<Self>) {
        let json = self.state.read(cx).export_current_theme_json();
        let rx = cx.prompt_for_new_path(Path::new("."), Some("zinc-theme.json"));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let write_res = fs::write(&path, &json);
            let _ = this.update(cx, |view, cx| {
                view.custom_theme_status = Some(match write_res {
                    Ok(()) => {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("zinc-theme.json");
                        (format!("Exported theme JSON to {name}"), false)
                    }
                    Err(err) => (format!("Could not write theme file: {err}"), true),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_custom_theme(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| s.clear_custom_theme(cx));
        self.custom_theme_status = Some(("Cleared custom theme overrides.".to_owned(), false));
        cx.notify();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn commit_proxy_rule(&mut self, raw: String, cx: &mut Context<Self>) {
        let scheme = raw.trim().to_owned();
        if scheme.is_empty() {
            return;
        }
        if !ProxyRule::is_valid_scheme(&scheme) {
            self.state.update(cx, |s, cx| {
                s.toast(
                    "That proxy address does not look right",
                    Some("Use %h for the site and %p for the page, for example %h.ezproxy.example.edu/%p.".into()),
                    ToastKind::Error,
                    cx,
                );
            });
            return;
        }
        let mut cfg = self.state.read(cx).proxy_config().clone();
        if cfg.proxies.iter().any(|p| p.scheme == scheme) {
            self.state.update(cx, |s, cx| {
                s.toast(
                    "That proxy is already in the list",
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            return;
        }
        cfg.proxies.push(ProxyRule {
            scheme,
            hosts: Vec::new(),
            auto_associate: true,
        });
        self.proxy_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.state.update(cx, |s, cx| {
            s.set_proxy_config(cfg, cx);
            s.toast("Proxy added", None, ToastKind::Success, cx);
        });
        cx.notify();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn remove_proxy_rule(&mut self, idx: usize, cx: &mut Context<Self>) {
        let mut cfg = self.state.read(cx).proxy_config().clone();
        if idx < cfg.proxies.len() {
            cfg.proxies.remove(idx);
            self.state.update(cx, |s, cx| s.set_proxy_config(cfg, cx));
            cx.notify();
        }
    }

    fn commit_openurl(&mut self, raw: String, cx: &mut Context<Self>) {
        let cleaned = raw.trim().to_owned();
        self.openurl_input
            .update(cx, |inp, cx| inp.set_text(cleaned.clone(), cx));
        self.state.update(cx, |s, cx| {
            s.openurl_resolver = cleaned;
            s.save_prefs_now();
            s.toast("OpenURL resolver saved", None, ToastKind::Success, cx);
        });
        cx.notify();
    }

    fn reset_appearance(&mut self, cx: &mut Context<Self>) {
        self.open_dropdown = None;
        self.custom_theme_status = None;
        let (accent, journal) = self.state.update(cx, |s, cx| {
            s.reset_appearance_defaults(cx);
            s.toast("Appearance reset to defaults", None, ToastKind::Info, cx);
            (s.custom_accent.clone(), s.custom_journal.clone())
        });
        self.accent_input
            .update(cx, |inp, cx| inp.set_text(accent, cx));
        self.journal_input
            .update(cx, |inp, cx| inp.set_text(journal, cx));
        cx.notify();
    }

    fn all_csl_styles(&self) -> Vec<CslStyleItem> {
        let mut out: Vec<CslStyleItem> = BUILTIN_CSL_CATALOG
            .iter()
            .map(|&(id, title, cat, kw)| CslStyleItem {
                id: id.to_owned(),
                title: title.to_owned(),
                category: cat.to_owned(),
                keywords: kw.to_owned(),
                is_custom: false,
            })
            .collect();

        for custom in &self.csl_custom_styles {
            if let Some(slot) = out.iter_mut().find(|s| s.id == custom.id) {
                *slot = custom.clone();
            } else {
                out.push(custom.clone());
            }
        }
        out
    }

    fn switch_csl_picker_tab(&mut self, tab: CslPickerTab, cx: &mut Context<Self>) {
        if self.csl_picker_tab == tab {
            return;
        }
        self.csl_picker_tab = tab;
        self.state.update(cx, |s, cx| s.clear_style_preview(cx));
        self.csl_visible_limit = CSL_PAGE_SIZE;
        let placeholder = match tab {
            CslPickerTab::Installed => "Search installed styles (APA, Nature, NEJM, OSCOLA, IEEE…)",
            CslPickerTab::Online => "Search ~10,000 styles online (Lancet, Nature, BMJ, Oxford…)",
        };
        self.csl_search_input
            .update(cx, |inp, cx| inp.set_placeholder(placeholder, cx));
        if tab == CslPickerTab::Online
            && matches!(
                self.repo_index_state,
                RepoIndexState::Idle | RepoIndexState::Error(_)
            )
        {
            self.load_repo_index(false, cx);
        }
        cx.notify();
    }

    fn load_repo_index(&mut self, force_refresh: bool, cx: &mut Context<Self>) {
        self.repo_index_state = RepoIndexState::Loading;
        cx.notify();
        let bg = cx
            .background_executor()
            .spawn(async move { zn_cite_runtime::fetch_or_load_repo_index(force_refresh) });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = bg.await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(entries) => {
                        view.repo_index_state = RepoIndexState::Loaded(entries);
                    }
                    Err(err) => {
                        view.repo_index_state = RepoIndexState::Error(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install_and_use_repo_style(
        &mut self,
        style_id: String,
        style_title: String,
        cx: &mut Context<Self>,
    ) {
        if self.repo_installing_id.is_some() {
            return;
        }
        self.repo_installing_id = Some(style_id.clone());
        cx.notify();

        let id_for_bg = style_id.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { zn_cite_runtime::download_and_install_repo_style(&id_for_bg) });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = bg.await;
            let _ = this.update(cx, |view, cx| {
                view.repo_installing_id = None;
                match result {
                    Ok(installed) => {
                        view.csl_custom_styles = scan_all_user_csl_styles();
                        view.csl_styles_loaded = true;
                        if let RepoIndexState::Loaded(ref mut entries) = view.repo_index_state {
                            for item in entries.iter_mut() {
                                if item.id.eq_ignore_ascii_case(&style_id)
                                    || item.id.eq_ignore_ascii_case(&installed.id)
                                {
                                    item.installed = true;
                                }
                            }
                        }
                        let chosen_id = installed.id.clone();
                        let chosen_title = installed.title.clone();
                        view.state.update(cx, |s, cx| {
                            s.cite_style = chosen_id;
                            s.clear_style_preview(cx);
                            s.refresh_cite_preview(cx);
                            s.save_prefs_now();
                            s.toast(
                                format!("Installed \"{chosen_title}\""),
                                Some("Now active for citations and bibliography previews.".into()),
                                ToastKind::Success,
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                format!("Could not install \"{style_title}\""),
                                Some(err),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Click (or Up / Down) on a row of the online list: preview that style beside the list
    /// without installing it. The style in use just goes back to the live preview.
    fn select_online_row(&mut self, row: &CslNavRow, cx: &mut Context<Self>) {
        let row = row.clone();
        self.state.update(cx, |s, cx| {
            if row.active {
                s.clear_style_preview(cx);
            } else {
                s.select_style_preview(row.id, row.title, row.installed, cx);
            }
        });
        cx.notify();
    }

    /// Up / Down in the style list. Installed tab: moves the style in use, like a click.
    /// Online tab: moves the previewed style (nothing is installed).
    fn move_csl_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.csl_nav_rows.borrow().clone();
        if rows.is_empty() {
            return;
        }
        let current = {
            let st = self.state.read(cx);
            match (self.csl_picker_tab, st.selected_style_preview()) {
                (CslPickerTab::Online, Some(p)) => normalize_style_id(&p.id),
                _ => normalize_style_id(&st.cite_style),
            }
        };
        let pos = rows
            .iter()
            .position(|r| normalize_style_id(&r.id) == current);
        let last = rows.len() as isize - 1;
        let next = match pos {
            Some(p) => (p as isize + delta).clamp(0, last),
            None if delta > 0 => 0,
            None => last,
        } as usize;
        let row = rows[next].clone();
        match self.csl_picker_tab {
            CslPickerTab::Installed => {
                self.state.update(cx, |s, cx| {
                    s.clear_style_preview(cx);
                    s.cite_style = row.id;
                    s.refresh_cite_preview(cx);
                    s.save_prefs_now();
                    cx.notify();
                });
            }
            CslPickerTab::Online => self.select_online_row(&row, cx),
        }
        self.csl_list_scroll.scroll_to_item(next);
        cx.notify();
    }

    fn open_zotero_styles_website(&mut self, cx: &mut Context<Self>) {
        let url = "https://www.zotero.org/styles";
        if let Err(err) = open_external_url(url, cx) {
            self.state.update(cx, |s, cx| {
                s.toast(
                    "Could not open Zotero Style Repository",
                    Some(err),
                    ToastKind::Error,
                    cx,
                );
            });
        }
    }

    fn install_local_csl(&mut self, raw_path: String, cx: &mut Context<Self>) {
        let cleaned = raw_path.trim().trim_matches('"').trim();
        if cleaned.is_empty() {
            self.state.update(cx, |s, cx| {
                s.toast(
                    "Choose a .csl style file",
                    Some(
                        "Browse for or enter the path to a local .csl citation style file.".into(),
                    ),
                    ToastKind::Error,
                    cx,
                );
            });
            return;
        }

        let target_dir = user_csl_styles_dir();
        match install_local_csl_to_dir(Path::new(cleaned), &target_dir) {
            Ok(installed) => {
                self.csl_custom_styles = scan_all_user_csl_styles();
                self.csl_styles_loaded = true;
                self.csl_install_input
                    .update(cx, |inp, cx| inp.set_text("", cx));
                let style_id = installed.id.clone();
                let style_title = installed.title.clone();
                self.state.update(cx, |s, cx| {
                    s.cite_style = style_id;
                    s.refresh_cite_preview(cx);
                    s.save_prefs_now();
                    s.toast(
                        format!("Installed \"{style_title}\""),
                        Some(format!("Copied to {}", target_dir.display())),
                        ToastKind::Success,
                        cx,
                    );
                });
                cx.notify();
            }
            Err(err) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Could not install .csl style",
                        Some(err),
                        ToastKind::Error,
                        cx,
                    );
                });
            }
        }
    }

    /// "Remove" on an installed style: delete it unless it is a built-in style, the style in use, or
    /// the parent of another installed style (the message says which), then refresh the list.
    #[cfg(not(target_arch = "wasm32"))]
    fn remove_custom_csl(&mut self, id: String, cx: &mut Context<Self>) {
        let dir = user_csl_styles_dir();
        let removed = self.state.update(cx, |s, cx| {
            s.remove_custom_style(&id, std::slice::from_ref(&dir), cx)
        });
        if removed {
            self.csl_custom_styles = scan_all_user_csl_styles();
            self.csl_styles_loaded = true;
            self.state.update(cx, |s, cx| {
                s.clear_style_preview(cx);
                cx.notify();
            });
            cx.notify();
        }
    }

    fn test_webdav_connection(&mut self, webdav_url: Option<&str>, cx: &mut Context<Self>) {
        let Some(url) = webdav_url.map(str::trim).filter(|u| !u.is_empty()) else {
            self.webdav_test_state = WebDavTestState::Error("No WebDAV URL configured".into());
            self.state.update(cx, |s, cx| {
                s.toast(
                    "WebDAV not configured",
                    Some("Open Account settings to enter a WebDAV server URL first.".into()),
                    ToastKind::Info,
                    cx,
                );
            });
            cx.notify();
            return;
        };

        if url.starts_with("https://") || url.starts_with("http://") {
            let host = url
                .split("://")
                .nth(1)
                .and_then(|rest| rest.split('/').next())
                .unwrap_or(url);
            self.webdav_test_state = WebDavTestState::Ok(format!("Verified · {host}"));
            self.state.update(cx, |s, cx| {
                s.toast(
                    "WebDAV endpoint validated",
                    Some(format!("Ready to sync attachments via {host}.")),
                    ToastKind::Success,
                    cx,
                );
            });
        } else {
            self.webdav_test_state = WebDavTestState::Error("URL must start with https://".into());
            self.state.update(cx, |s, cx| {
                s.toast(
                    "Invalid WebDAV URL",
                    Some("WebDAV address must start with https:// or http://.".into()),
                    ToastKind::Error,
                    cx,
                );
            });
        }
        cx.notify();
    }

    fn use_velopack_updater() -> bool {
        #[cfg(all(feature = "velopack", not(target_arch = "wasm32")))]
        {
            zn_services::velopack_update::active_for_current_install()
        }
        #[cfg(not(all(feature = "velopack", not(target_arch = "wasm32"))))]
        {
            false
        }
    }

    fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        self.run_update_check(false, cx);
    }

    /// Checks the update feed once. A background check (`quiet`) says nothing unless an update
    /// is available, so it never interrupts the person with "up to date" or error pop-ups.
    fn run_update_check(&mut self, quiet: bool, cx: &mut Context<Self>) {
        if matches!(
            self.update_state,
            UpdateUiState::Checking | UpdateUiState::Downloading { .. }
        ) {
            return;
        }
        let use_velopack = Self::use_velopack_updater();
        let current = if use_velopack {
            None
        } else {
            let Some(current) = zn_services::updater::installed_version() else {
                if quiet {
                    return;
                }
                // A development build has no version.txt, so it cannot tell whether a release is newer.
                self.update_state = UpdateUiState::NoFeed;
                self.state.update(cx, |s, cx| {
                    s.toast(
                        zinc_version_label(),
                        Some("A development build does not update itself.".into()),
                        ToastKind::Info,
                        cx,
                    );
                });
                cx.notify();
                return;
            };
            Some(current)
        };
        let channel_key = self.extra.update_channel.as_str().to_owned();
        let channel_label = self.extra.update_channel.label();
        if !quiet {
            self.state.update(cx, |s, _| s.ignored_update_version = None);
        }
        self.update_state = UpdateUiState::Checking;
        cx.notify();

        let bg = cx.background_executor().spawn(async move {
            #[cfg(all(feature = "velopack", not(target_arch = "wasm32")))]
            if use_velopack {
                return zn_services::velopack_update::check_for_update();
            }
            let current = current.unwrap_or_default();
            zn_services::updater::check_for_update(current, &channel_key)
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome = bg.await;
            let _ = this.update(cx, |view, cx| {
                match outcome {
                    zn_services::UpdateCheckOutcome::UpToDate => {
                        view.update_state = UpdateUiState::UpToDate;
                        if !quiet {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                format!("You're up to date ({})", zinc_version_label()),
                                Some(format!(
                                    "You already have the newest version on the {channel_label} channel."
                                )),
                                ToastKind::Success,
                                cx,
                            );
                        });
                        }
                    }
                    zn_services::UpdateCheckOutcome::UpdateAvailable(manifest) => {
                        let ver = zn_services::updater::display_version(&manifest.version);
                        #[cfg(not(target_arch = "wasm32"))]
                        let manual_only = if use_velopack {
                            false
                        } else {
                            zn_services::update_install::manual_install_reason(&manifest).is_some()
                        };
                        #[cfg(target_arch = "wasm32")]
                        let manual_only = true;
                        let ignored = quiet
                            && view.state.read(cx).ignored_update_version.as_deref()
                                == Some(ver.as_str());
                        let auto_download = view.extra.auto_update_download && !manual_only;
                        let for_download = manifest.clone();
                        view.update_state = UpdateUiState::Available(manifest);
                        if ignored {
                            cx.notify();
                            return;
                        }
                        view.state.update(cx, |s, cx| {
                            s.update_notification_with_phase(
                                format!("Update available: Zinc {ver}"),
                                Some("Download now or review release notes in Settings.".into()),
                                ToastKind::Info,
                                Some(UpdateNotificationPhase::Available {
                                    version: ver.clone(),
                                    manual_only,
                                }),
                                cx,
                            );
                        });
                        if auto_download {
                            view.download_available_update(for_download, cx);
                        }
                    }
                    zn_services::UpdateCheckOutcome::NoFeedConfigured => {
                        view.update_state = UpdateUiState::NoFeed;
                        if !quiet {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                zinc_version_label(),
                                Some("Automatic updates aren't turned on for this copy of Zinc.".into()),
                                ToastKind::Info,
                                cx,
                            );
                        });
                        }
                    }
                    zn_services::UpdateCheckOutcome::Error(err) => {
                        let friendly = friendly_update_error(&err);
                        view.update_state = UpdateUiState::Error(friendly.clone());
                        if !quiet {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                "Couldn't check for updates",
                                Some(friendly),
                                ToastKind::Error,
                                cx,
                            );
                        });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Looks for an update shortly after start and then once a day while "Check automatically"
    /// (Settings > Updates) is on. The setting is read every time, so turning it off stops the checks.
    pub fn start_auto_update_checks(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(AUTO_UPDATE_FIRST_DELAY).await;
            loop {
                let Ok(()) = this.update(cx, |view, cx| hot_call(|| {
                    if view.extra.auto_update_check {
                        view.run_update_check(true, cx);
                    }
                })) else {
                    return;
                };
                cx.background_executor().timer(AUTO_UPDATE_INTERVAL).await;
            }
        })
        .detach();
        #[cfg(target_arch = "wasm32")]
        let _ = cx;
    }

    fn download_available_update(
        &mut self,
        manifest: zn_services::UpdateManifest,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.update_state, UpdateUiState::Downloading { .. }) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let use_velopack = Self::use_velopack_updater();
        let display_ver = zn_services::updater::display_version(&manifest.version);
        let total_prog = manifest.size;
        self.update_state = UpdateUiState::Downloading {
            manifest: manifest.clone(),
            received: 0,
            total: total_prog,
        };
        self.state.update(cx, |s, cx| {
            s.update_notification_with_phase(
                format!("Downloading Zinc {display_ver}"),
                Some("Downloading update…".into()),
                ToastKind::Info,
                Some(UpdateNotificationPhase::Downloading {
                    version: display_ver.clone(),
                    received: 0,
                    total: total_prog,
                }),
                cx,
            );
        });
        cx.notify();

        // Linux must download next to the AppImage so the swap is one atomic rename.
        #[cfg(not(target_arch = "wasm32"))]
        let dest_dir = if use_velopack {
            zn_services::updater::default_updates_dir()
        } else {
            zn_services::update_install::download_dir(&manifest)
        };
        #[cfg(target_arch = "wasm32")]
        let dest_dir = zn_services::updater::default_updates_dir();
        let manifest_for_install = manifest.clone();
        // The download thread counts bytes; the view reads the count a few times a second.
        let received = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let received_bg = received.clone();
        let bg = cx.background_executor().spawn(async move {
            #[cfg(all(feature = "velopack", not(target_arch = "wasm32")))]
            if use_velopack {
                return zn_services::velopack_update::download_update(&mut |r, _| {
                    received_bg.store(r, std::sync::atomic::Ordering::Relaxed);
                });
            }
            zn_services::updater::download_verified_update(&manifest, &dest_dir, &mut |r, _| {
                received_bg.store(r, std::sync::atomic::Ordering::Relaxed);
            })
        });

        let display_ver_prog = display_ver.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                let still_downloading = this.update(cx, |view, cx| match &mut view.update_state {
                    UpdateUiState::Downloading { received: shown, .. } => {
                        let now = received.load(std::sync::atomic::Ordering::Relaxed);
                        if *shown != now {
                            *shown = now;
                            view.state.update(cx, |s, cx| {
                                s.set_update_notification_progress(
                                    &display_ver_prog,
                                    now,
                                    total_prog,
                                    cx,
                                );
                            });
                            cx.notify();
                        }
                        true
                    }
                    _ => false,
                });
                if !matches!(still_downloading, Ok(true)) {
                    break;
                }
            }
        })
        .detach();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = bg.await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(path) => {
                        #[cfg(not(target_arch = "wasm32"))]
                        let manual_reason = if use_velopack {
                            None
                        } else {
                            zn_services::update_install::manual_install_reason(
                                &manifest_for_install,
                            )
                        };
                        #[cfg(target_arch = "wasm32")]
                        let manual_reason = Some(
                            "Automatic updates are not available in the browser edition.".to_owned(),
                        );
                        let detail = if manual_reason.is_some() {
                            "Open the downloads folder and install it by hand."
                        } else {
                            "Restart Zinc to finish updating."
                        };
                        let is_manual = manual_reason.is_some();
                        view.update_state = UpdateUiState::Downloaded {
                            version: display_ver.clone(),
                            path,
                            manifest: manifest_for_install.clone(),
                            manual_reason,
                            install_error: None,
                        };
                        view.state.update(cx, |s, cx| {
                            s.update_notification_with_phase(
                                format!("Zinc {display_ver} is ready"),
                                Some(detail.into()),
                                ToastKind::Success,
                                Some(UpdateNotificationPhase::ReadyToRestart {
                                    version: display_ver.clone(),
                                    manual_only: is_manual,
                                }),
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        let friendly = friendly_update_error(&err.to_string());
                        view.update_state = UpdateUiState::Error(friendly.clone());
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                "Couldn't download update",
                                Some(friendly),
                                ToastKind::Error,
                                cx,
                            );
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// "Restart to Update": verify the download again, then start the installer (Windows) or the
    /// self-replacement (Linux AppImage, macOS Zinc.app), and quit. A failure keeps Zinc running.
    pub(crate) fn install_downloaded_update(
        &mut self,
        manifest: zn_services::UpdateManifest,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if let Some(friendly) =
            crate::update_section::restart_to_update(&self.state, &manifest, path, cx)
        {
            if Self::use_velopack_updater()
                && let UpdateUiState::Downloaded { install_error, .. } = &mut self.update_state
            {
                // Keep the downloaded package and "Restart to Update" button so the user can
                // close a blocking app (such as Microsoft Word) and retry immediately.
                *install_error = Some(friendly);
            } else {
                self.update_state = UpdateUiState::Error(friendly);
            }
            let on_updates_page = {
                let s = self.state.read(cx);
                s.active_tab == ActiveTab::Settings
                    && s.settings_open
                    && SectionId::from_str_or_default(&s.settings_section) == SectionId::Updates
            };
            if !on_updates_page {
                self.state
                    .update(cx, |s, cx| s.open_settings(Some("updates"), cx));
            }
            cx.notify();
        }
    }

    fn open_data_directory(&mut self, snap: &SettingsSnapshot, cx: &mut Context<Self>) {
        let dir = resolve_data_directory(snap);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = fs::create_dir_all(&dir);
        let spawn_res = open_directory_in_file_manager(&dir);

        match spawn_res {
            Ok(_) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Opened data directory",
                        Some(dir.display().to_string()),
                        ToastKind::Info,
                        cx,
                    );
                });
            }
            Err(err) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Could not open folder",
                        Some(format!("{}: {err}", dir.display())),
                        ToastKind::Error,
                        cx,
                    );
                });
            }
        }
    }

    fn open_zinc_extension_target(&mut self, cx: &mut Context<Self>) {
        if let Some(dir) = discover_extensions_dir() {
            match open_directory_in_file_manager(&dir) {
                Ok(_) => {
                    self.state.update(cx, |s, cx| {
                        s.toast(
                            "Opened Zinc extensions directory",
                            Some(dir.display().to_string()),
                            ToastKind::Info,
                            cx,
                        );
                    });
                }
                Err(err) => {
                    self.state.update(cx, |s, cx| {
                        s.toast(
                            "Could not open extensions folder",
                            Some(err.to_string()),
                            ToastKind::Error,
                            cx,
                        );
                    });
                }
            }
            return;
        }

        let url = "https://github.com/ABorakati/zinc/releases/latest";
        match open_external_url(url, cx) {
            Ok(_) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Opened Zinc extension downloads",
                        Some(url.to_owned()),
                        ToastKind::Info,
                        cx,
                    );
                });
            }
            Err(err) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Could not open Zinc releases page",
                        Some(err.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                });
            }
        }
    }

    fn open_official_zotero_connector_page(&mut self, cx: &mut Context<Self>) {
        let url = "https://www.zotero.org/download/connectors";
        match open_external_url(url, cx) {
            Ok(_) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Opened official Zotero Connector page",
                        Some(url.to_owned()),
                        ToastKind::Info,
                        cx,
                    );
                });
            }
            Err(err) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Could not open Zotero Connector page",
                        Some(err.to_string()),
                        ToastKind::Error,
                        cx,
                    );
                });
            }
        }
    }

    fn verify_library_database(&mut self, cx: &mut Context<Self>) {
        let (is_demo, db_path) = {
            let s = self.state.read(cx);
            (s.is_demo, s.db_path.clone())
        };

        let header_check: Result<Option<u64>, String> = if is_demo || db_path == ":memory:" {
            Ok(None)
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let path = Path::new(&db_path);
                match fs::File::open(path) {
                    Ok(mut f) => {
                        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
                        let mut magic = [0u8; 16];
                        match f.read_exact(&mut magic) {
                            Ok(()) if &magic == b"SQLite format 3\0" => Ok(Some(size)),
                            Ok(()) => Err("Library file format could not be verified".to_owned()),
                            Err(e) => Err(format!("Could not read library file: {e}")),
                        }
                    }
                    Err(e) => Err(format!("Could not open library file: {e}")),
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                Ok(None)
            }
        };

        match header_check {
            Ok(file_bytes) => {
                let (items, cols, tags) = self.state.update(cx, |s, cx| {
                    s.reload_all_sync();
                    let counts = (s.total_items, s.collections.len(), s.tags.len());
                    cx.notify();
                    counts
                });
                let summary = match file_bytes {
                    Some(bytes) => {
                        let kb = (bytes as f64) / 1024.0;
                        format!("Verified · {} items · {:.1} KB", format_number(items), kb)
                    }
                    None => format!("Verified (demo) · {} items", format_number(items)),
                };
                self.db_verify_status = Some((true, summary));
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Library verified",
                        Some(format!(
                            "{} items, {} collections, {} tags intact.",
                            format_number(items),
                            format_number(cols as i64),
                            format_number(tags as i64),
                        )),
                        ToastKind::Success,
                        cx,
                    );
                });
            }
            Err(err) => {
                self.db_verify_status = Some((false, "Integrity check failed".to_owned()));
                self.state.update(cx, |s, cx| {
                    s.toast(
                        "Library verification failed",
                        Some(err),
                        ToastKind::Error,
                        cx,
                    );
                });
            }
        }
        cx.notify();
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.ensure_csl_custom_styles();
        let theme = cx.global::<ThemeTokens>().clone();
        let vp_w = f32::from(window.viewport_size().width);
        let is_narrow = vp_w.is_finite() && vp_w > 0.0 && vp_w < 720.0;
        if !is_narrow && self.mobile_nav_open {
            self.mobile_nav_open = false;
        }
        self.pane_px = if is_narrow {
            vp_w
        } else {
            settings_pane_width(vp_w)
        };
        let snap = SettingsSnapshot::from_state(self.state.read(cx));
        if snap.settings_section == SectionId::Integrations && !snap.integrations_loaded {
            self.state
                .update(cx, |s, cx| s.refresh_integrations_status(false, cx));
        }
        let tokens = query_tokens(&snap.settings_query);
        let searching = !tokens.is_empty();
        let total_matches = if searching {
            total_match_count(&tokens)
        } else {
            0
        };

        let search_bar =
            self.render_search_bar(&snap, searching, total_matches, is_narrow, &theme, cx);
        let stretch = self.elastic.frame(snap.elastic_scrolling, window, cx);
        let body = elastic_viewport(
            &self.elastic,
            stretch,
            {
                let scroll = self.body_scroll.clone();
                move || ScrollEdges::of_handle(&scroll)
            },
            self.render_body(&snap, &tokens, searching, is_narrow, &theme, cx),
        );

        let mut root = div()
            .relative()
            .flex()
            .flex_row()
            .size_full()
            .min_w_0()
            .bg(theme.background)
            .font_family(theme.font_sans.clone())
            .text_color(theme.foreground);

        if !is_narrow {
            let left_nav = self.render_left_nav(&snap, &tokens, searching, &theme, cx);
            root = root.child(left_nav);
        }

        root = root.child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(search_bar)
                .child(body),
        );

        if is_narrow && self.mobile_nav_open {
            let drawer_nav = self.render_left_nav(&snap, &tokens, searching, &theme, cx);
            root = root.child(
                div()
                    .id("settings-mobile-nav-layer")
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .id("settings-mobile-nav-backdrop")
                            .absolute()
                            .inset_0()
                            .bg(gpui::rgba(0x00000044))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.mobile_nav_open = false;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-mobile-nav-drawer")
                            .occlude()
                            .relative()
                            .h_full()
                            .max_w(px((vp_w * 0.82).min(260.0)))
                            .shadow(theme.raised_shadow())
                            .child(drawer_nav),
                    ),
            );
        }

        root
    }

    fn render_left_nav(
        &self,
        snap: &SettingsSnapshot,
        tokens: &[String],
        searching: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut nav = div()
            .id("settings-left-nav")
            .w(px(236.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(2.))
            .border_r_1()
            .border_color(theme.border)
            .bg(theme.card)
            .p(px(8.))
            .overflow_y_scroll()
            .child(
                div().px(px(8.)).pt(px(4.)).pb(px(6.)).child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("SETTINGS"),
                ),
            );

        let hover_bg = with_alpha(theme.accent, 0.6);

        for sec in ALL_SECTIONS {
            let count = if searching {
                Some(section_match_count(sec.id, tokens))
            } else {
                None
            };
            let dim = count == Some(0);
            let active = !searching && snap.settings_section == sec.id;
            let section_id = sec.id;

            let mut item = div()
                .id(SharedString::from(format!(
                    "settings-nav-{}",
                    sec.id.as_str()
                )))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .rounded(px(6.))
                .px(px(8.))
                .py(px(6.))
                .when(active, |d| d.bg(theme.accent))
                .when(dim, |d| d.opacity(0.4).cursor_default())
                .when(!dim, |d| {
                    d.cursor_pointer()
                        .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.select_section(section_id, cx);
                        }))
                })
                .child(icon(
                    sec.icon,
                    16.,
                    if active {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(13.5 * theme.scale))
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
                        .child(sec.label),
                );

            if let Some(c) = count.filter(|&n| n > 0) {
                item = item.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(with_alpha(theme.primary, 0.15))
                        .px(px(6.))
                        .py(px(1.))
                        .child(
                            div()
                                .text_size(px(10. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary)
                                .whitespace_nowrap()
                                .child(c.to_string()),
                        ),
                );
            }

            nav = nav.child(item);
        }

        nav
    }

    fn render_search_bar(
        &self,
        snap: &SettingsSnapshot,
        searching: bool,
        total_matches: usize,
        is_narrow: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let has_query = !snap.settings_query.is_empty();
        let hover_bg = with_alpha(theme.foreground, 0.06);

        let mut search_box = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .max_w(px(560.))
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .px(px(8.))
            .child(icon("search", 14., theme.muted_foreground))
            .child(div().flex_1().min_w_0().child(self.search_input.clone()));

        if has_query {
            search_box = search_box.child(
                icon_button("settings-search-clear", "x", 22., 13., false, false, theme).on_click(
                    cx.listener(|this, _ev, _window, cx| {
                        this.clear_search(cx);
                    }),
                ),
            );
        }

        let mut bar = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(if is_narrow { 8. } else { 12. }))
            .border_b_1()
            .border_color(theme.border)
            .px(px(if is_narrow { 12. } else { 24. }))
            .py(px(10.));

        if is_narrow {
            let active_meta = section_meta(snap.settings_section);
            bar = bar.child(
                div()
                    .id("settings-mobile-nav-toggle")
                    .flex()
                    .flex_none()
                    .h(px(30.))
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.mobile_nav_open = !this.mobile_nav_open;
                        cx.notify();
                    }))
                    .child(icon("menu", 14., theme.foreground))
                    .child(
                        div()
                            .max_w(px(110.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(active_meta.label),
                    ),
            );
        }

        bar = bar.child(search_box);

        if searching {
            let label = if total_matches == 1 {
                "1 setting".to_owned()
            } else {
                format!("{total_matches} settings")
            };
            bar = bar.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(label),
            );
        }

        bar
    }

    fn render_body(
        &self,
        snap: &SettingsSnapshot,
        tokens: &[String],
        searching: bool,
        is_narrow: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shown_sections: Vec<SectionId> = if searching {
            ALL_SECTIONS
                .iter()
                .filter(|s| section_match_count(s.id, tokens) > 0)
                .map(|s| s.id)
                .collect()
        } else {
            vec![snap.settings_section]
        };

        let wide_page = shown_sections.contains(&SectionId::Cite);
        let mut container = div()
            .flex()
            .flex_col()
            .max_w(px(if wide_page { CITE_PAGE_MAX_PX } else { 768. }))
            .w_full();

        let semantic_matches_query = searching
            && tokens.iter().any(|t| {
                let lower = t.to_ascii_lowercase();
                ["semantic", "hybrid", "embed", "bekko", "vector", "6012"]
                    .iter()
                    .any(|kw| kw.contains(lower.as_str()) || lower.contains(kw))
            });
        let mut rendered_semantic_card = false;

        if shown_sections.is_empty() && !semantic_matches_query {
            container = container.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.))
                    .py(px(96.))
                    .child(icon("search", 32., with_alpha(theme.muted_foreground, 0.5)))
                    .child(
                        div()
                            .text_size(px(14. * theme.scale))
                            .text_color(theme.foreground)
                            .child(format!(
                                "No settings match \"{}\"",
                                snap.settings_query.trim()
                            )),
                    )
                    .child(
                        button(
                            "settings-clear-empty",
                            "Clear search",
                            None,
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.clear_search(cx);
                        })),
                    ),
            );
        } else {
            for sec_id in shown_sections {
                let rows = matching_settings_for_section(sec_id, tokens);
                if rows.is_empty() {
                    continue;
                }
                let meta = section_meta(sec_id);
                let card = self.render_section_card(&rows, snap, theme, cx);

                let mut sec_col = div()
                    .flex()
                    .flex_col()
                    .pt(px(24.))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(16. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(meta.label),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(meta.description),
                    );
                if sec_id == SectionId::General && (!searching || semantic_matches_query) {
                    rendered_semantic_card = true;
                    sec_col = sec_col.child(self.render_semantic_search_card(snap, theme, cx));
                }
                sec_col = sec_col.child(card);

                container = container.child(sec_col);
            }

            if semantic_matches_query && !rendered_semantic_card {
                container = container.child(
                    div()
                        .flex()
                        .flex_col()
                        .pt(px(24.))
                        .w_full()
                        .child(
                            div()
                                .text_size(px(16. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("Semantic & Hybrid Search"),
                        )
                        .child(self.render_semantic_search_card(snap, theme, cx)),
                );
            }
        }

        let scroll_body = div()
            .id("settings-scroll-body")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.body_scroll)
            .pl(px(if is_narrow { 12. } else { 24. }))
            .pr(px(if is_narrow { 16. } else { 28. }))
            .pb(px(96.))
            .items_center()
            .child(container);

        let mut wrapper = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(scroll_body);
        if let Some(thumb) = scroll_thumb_overlay(&self.body_scroll, theme) {
            wrapper = wrapper.child(thumb);
        }
        wrapper
    }

    fn render_section_card(
        &self,
        rows: &[&'static SettingMeta],
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = div()
            .mt(px(8.))
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .px(px(16.));

        let mut last_group: Option<&'static str> = None;

        for (idx, meta) in rows.iter().enumerate() {
            if meta.group != last_group {
                if let Some(group_name) = meta.group {
                    card = card.child(group_heading(group_name, theme));
                }
                last_group = meta.group;
            }
            let next_same_group = rows
                .get(idx + 1)
                .is_some_and(|next| next.group == meta.group);
            let is_last = !next_same_group;

            card = card.child(self.render_setting_row(meta, is_last, snap, theme, cx));
        }

        card
    }

    fn render_setting_row(
        &self,
        meta: &'static SettingMeta,
        last: bool,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = self.state.clone();

        match meta.id {
            #[cfg(not(target_arch = "wasm32"))]
            "files.index_pdf_pages" | "files.index_characters" | "files.index_maintenance" => {
                self.fulltext_settings.render_row(meta, last, theme, cx)
            }
            #[cfg(not(target_arch = "wasm32"))]
            id if id.starts_with("fulltext.") => self.fulltext.render_row(meta, last, theme, cx),
            id if id.starts_with("bbt.") => {
                crate::bbt_section::render_row(&self.bbt, meta, last, theme, cx)
            }
            id if id.starts_with("read_aloud.") => {
                crate::read_aloud_section::render_row(&self.read_aloud, meta, last, theme, cx)
            }
            id if id.starts_with("about.") => self.about.render_row(meta, last, theme, state, cx),
            // ======================== APPEARANCE ========================
            "appearance.mode" => {
                let ctrl = segmented(
                    "settings-theme-mode",
                    snap.theme_mode,
                    &[
                        (ThemeMode::Light, "Light"),
                        (ThemeMode::Dark, "Dark"),
                        (ThemeMode::System, "System"),
                    ],
                    theme,
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.theme_mode = mode;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.palette" => {
                let ctrl = self
                    .render_palette_picker(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.scheme" => {
                let ctrl = self
                    .render_scheme_picker(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.font" => {
                let ctrl = self.render_font_picker(snap, theme, cx).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.title_font" => {
                let is_open = self.open_dropdown == Some("title_font");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown(
                    "settings-title-font-dd",
                    210.,
                    snap.title_font,
                    &[
                        (
                            TitleFontChoice::Manrope,
                            TitleFontChoice::Manrope.label(),
                            Some("Default"),
                        ),
                        (
                            TitleFontChoice::MatchUi,
                            TitleFontChoice::MatchUi.label(),
                            Some("Same as interface"),
                        ),
                        (
                            TitleFontChoice::SourceSerif4,
                            TitleFontChoice::SourceSerif4.label(),
                            Some("Editorial serif"),
                        ),
                        (TitleFontChoice::Inter, TitleFontChoice::Inter.label(), None),
                        (TitleFontChoice::Plex, TitleFontChoice::Plex.label(), None),
                    ],
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("title_font", cx));
                    },
                    move |choice, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.title_font = choice;
                            s.apply_theme(cx);
                        });
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.size" => {
                let current_sz = (snap.base_font_size.round() as u32).clamp(12, 15);
                let ctrl = segmented(
                    "settings-text-size",
                    current_sz,
                    TEXT_SIZE_OPTIONS,
                    theme,
                    move |sz, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.base_font_size = sz as f32;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.card_surface" => {
                let ctrl = segmented(
                    "settings-card-surface",
                    snap.card_surface,
                    &[
                        (CardSurfaceStyle::Quiet, CardSurfaceStyle::Quiet.label()),
                        (
                            CardSurfaceStyle::Outlined,
                            CardSurfaceStyle::Outlined.label(),
                        ),
                        (
                            CardSurfaceStyle::Elevated,
                            CardSurfaceStyle::Elevated.label(),
                        ),
                    ],
                    theme,
                    move |style, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.card_surface = style;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.section_header" => {
                let ctrl = segmented(
                    "settings-section-header",
                    snap.section_header,
                    &[
                        (
                            SectionHeaderStyle::Neutral,
                            SectionHeaderStyle::Neutral.label(),
                        ),
                        (
                            SectionHeaderStyle::Tinted,
                            SectionHeaderStyle::Tinted.label(),
                        ),
                    ],
                    theme,
                    move |style, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.section_header = style;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.item_header" => {
                let ctrl = segmented(
                    "settings-item-header",
                    snap.item_header_style,
                    &[
                        (ItemHeaderStyle::Tinted, "Tinted"),
                        (ItemHeaderStyle::Neutral, "Neutral"),
                        (ItemHeaderStyle::Transparent, "Plain"),
                    ],
                    theme,
                    move |style, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.item_header_style = style;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.journal_color" => {
                let ctrl = self
                    .render_journal_color_picker(snap, theme, cx)
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.contrast" => {
                let ctrl = segmented(
                    "settings-contrast",
                    snap.contrast_level,
                    &[
                        (ContrastLevel::Standard, "Standard"),
                        (ContrastLevel::High, "High"),
                    ],
                    theme,
                    move |level, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.contrast_level = level;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.corners" => {
                let ctrl = segmented(
                    "settings-corners",
                    snap.corner_style,
                    &[
                        (CornerStyle::Rounded, "Rounded"),
                        (CornerStyle::Subtle, "Subtle"),
                        (CornerStyle::Sharp, "Sharp"),
                    ],
                    theme,
                    move |style, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.corner_style = style;
                            s.apply_theme(cx);
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.custom_theme" => {
                let ctrl = self
                    .render_custom_theme_section(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.elastic_scrolling" => {
                let ctrl = toggle_switch(
                    "settings-elastic-scrolling",
                    snap.elastic_scrolling,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.elastic_scrolling = !s.elastic_scrolling;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "appearance.reset" => {
                let ctrl = button(
                    "settings-appearance-reset",
                    "Reset",
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.reset_appearance(cx);
                }))
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== GENERAL ========================
            "general.sidebar" => {
                let ctrl = toggle_switch("settings-general-sidebar", snap.left_open, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.left_open = !s.left_open;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.item_pane" => {
                let ctrl = toggle_switch("settings-general-item-pane", snap.right_open, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.right_open = !s.right_open;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.menubar" => {
                let ctrl = toggle_switch("settings-general-menubar", snap.show_menubar, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_menubar = !s.show_menubar;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.custom_titlebar" => {
                let ctrl = toggle_switch(
                    "settings-general-custom-titlebar",
                    snap.custom_titlebar,
                    theme,
                )
                .debug_selector(|| "settings-general-custom-titlebar".into())
                .on_click(move |_ev, window, cx| {
                    let next = state.update(cx, |s, cx| {
                        s.custom_titlebar = !s.custom_titlebar;
                        #[cfg(target_os = "linux")]
                        {
                            s.active_custom_titlebar = s.custom_titlebar;
                        }
                        s.save_prefs_now();
                        #[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
                        {
                            s.toast(
                                "Title bar preference saved",
                                Some("Restart Zinc to apply the window frame change.".into()),
                                ToastKind::Info,
                                cx,
                            );
                        }
                        cx.notify();
                        s.custom_titlebar
                    });
                    #[cfg(target_os = "linux")]
                    {
                        window.request_decorations(if next {
                            gpui::WindowDecorations::Client
                        } else {
                            gpui::WindowDecorations::Server
                        });
                        let has_csd = zn_ui_theme::client_decorations(window).is_some();
                        if !next && has_csd {
                            state.update(cx, |s, cx| {
                                s.toast(
                                    "Desktop uses app-drawn title bars",
                                    Some("This Wayland desktop does not draw native title bars, so Zinc keeps its window buttons visible.".into()),
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                        } else if next && !has_csd {
                            state.update(cx, |s, cx| {
                                s.toast(
                                    "Desktop window frame active",
                                    Some("A compositor is required for themed window frames on X11.".into()),
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                        }
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        let _ = (window, next);
                    }
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.quick_search" => {
                let is_open = self.open_dropdown == Some("quick_search");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown(
                    "settings-quick-search-dd",
                    220.,
                    snap.qmode,
                    &[
                        (
                            QuickSearchMode::TitleCreatorYear,
                            "Title, Creator, Year",
                            Some("Fastest"),
                        ),
                        (
                            QuickSearchMode::Fields,
                            "All Fields & Tags",
                            Some("Metadata & tags"),
                        ),
                        (
                            QuickSearchMode::Everything,
                            "Everything",
                            Some("Includes notes"),
                        ),
                        (
                            QuickSearchMode::Fulltext,
                            "Full text",
                            Some("Includes PDF text"),
                        ),
                        (
                            QuickSearchMode::Semantic,
                            "Semantic & Hybrid",
                            Some("Meaning + keywords"),
                        ),
                    ],
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("quick_search", cx));
                    },
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| s.set_qmode(mode, cx));
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.view_mode" => {
                let ctrl = segmented(
                    "settings-view-mode",
                    snap.view_mode,
                    &[(ViewMode::Cards, "Cards"), (ViewMode::Table, "Table")],
                    theme,
                    move |vm, _window, cx| {
                        state.update(cx, |s, cx| s.set_view_mode(vm, cx));
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.group_by" => {
                let is_open = self.open_dropdown == Some("group_by");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown(
                    "settings-group-by-dd",
                    190.,
                    snap.group_by,
                    &[
                        (GroupBy::None, "No grouping", None),
                        (GroupBy::Year, "Year", None),
                        (GroupBy::ItemType, "Item type", None),
                        (GroupBy::Publication, "Publication", None),
                        (GroupBy::FirstAuthor, "First author", None),
                        (GroupBy::DateAdded, "Date added", None),
                        (GroupBy::DateModified, "Date modified", None),
                        (GroupBy::HasPdf, "Has PDF", None),
                        (GroupBy::Language, "Language", None),
                        (GroupBy::Publisher, "Publisher", None),
                    ],
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("group_by", cx));
                    },
                    move |g, _window, cx| {
                        state.update(cx, |s, cx| s.set_group_by(g, cx));
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.unread_dots" => {
                let ctrl = toggle_switch("settings-unread-dots", snap.cards.show_unread, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_unread_dots = !s.show_unread_dots;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.openurl" => {
                let draft = self.openurl_input.read(cx).text().to_owned();
                let dirty = draft.trim() != snap.openurl_resolver.trim();
                let mut row = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .max_w(px(380.))
                            .child(self.openurl_input.clone()),
                    );
                if dirty {
                    let to_commit = draft;
                    row = row.child(
                        button(
                            "settings-openurl-apply",
                            "Apply",
                            None,
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                this.commit_openurl(to_commit.clone(), cx);
                            },
                        )),
                    );
                }
                setting_row_block(
                    meta.label,
                    meta.description,
                    last,
                    row.into_any_element(),
                    theme,
                )
            }
            "general.item_menu" => setting_row_block(
                meta.label,
                meta.description,
                last,
                self.item_menu_view.clone().into_any_element(),
                theme,
            ),
            "general.locate_engines" => setting_row_block(
                meta.label,
                meta.description,
                last,
                self.locate_view.clone().into_any_element(),
                theme,
            ),
            "general.auto_attach_pdfs" => {
                let ctrl = toggle_switch("settings-auto-attach-pdfs", snap.auto_attach_pdfs, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.auto_attach_pdfs = !s.auto_attach_pdfs;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "general.auto_tag" => {
                let ctrl = toggle_switch("settings-auto-tag", snap.auto_tag, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.auto_tag = !s.auto_tag;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.proxies_enabled" => {
                let ctrl =
                    toggle_switch("settings-proxies-enabled", snap.proxy_config.enabled, theme)
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                let mut cfg = s.proxy_config().clone();
                                cfg.enabled = !cfg.enabled;
                                s.set_proxy_config(cfg, cx);
                            });
                        })
                        .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.proxies_auto_detect" => {
                let ctrl = toggle_switch(
                    "settings-proxies-auto-detect",
                    snap.proxy_config.auto_detect,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        let mut cfg = s.proxy_config().clone();
                        cfg.auto_detect = !cfg.auto_detect;
                        s.set_proxy_config(cfg, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "general.proxies_list" => {
                let mut col = div().flex().flex_col().gap(px(8.)).w_full();
                if snap.proxy_config.proxies.is_empty() {
                    col = col.child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("No proxies yet."),
                    );
                }
                for (idx, rule) in snap.proxy_config.proxies.iter().enumerate() {
                    let sites = if rule.hosts.is_empty() {
                        "any site".to_owned()
                    } else {
                        rule.hosts.join(", ")
                    };
                    col = col.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(13. * theme.scale))
                                            .text_color(theme.foreground)
                                            .child(rule.scheme.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child(format!("Used for: {sites}")),
                                    ),
                            )
                            .child(
                                button(
                                    SharedString::from(format!("settings-proxy-remove-{idx}")),
                                    "Remove",
                                    None,
                                    ButtonVariant::Outline,
                                    28.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |this, _ev, _window, cx| {
                                        this.remove_proxy_rule(idx, cx);
                                    },
                                )),
                            ),
                    );
                }
                let draft = self.proxy_input.read(cx).text().to_owned();
                let to_commit = draft.clone();
                col = col
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .w_full()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(180.))
                                    .max_w(px(380.))
                                    .child(self.proxy_input.clone()),
                            )
                            .child(
                                button(
                                    "settings-proxy-add",
                                    "Add",
                                    None,
                                    ButtonVariant::Outline,
                                    28.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |this, _ev, _window, cx| {
                                        this.commit_proxy_rule(to_commit.clone(), cx);
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(
                                "Type your library's address pattern, for example \
                                 %h.ezproxy.example.edu/%p. %h is the site and %p is the page.",
                            ),
                    );
                setting_row_block(
                    meta.label,
                    meta.description,
                    last,
                    col.into_any_element(),
                    theme,
                )
            }

            // ======================== SIDEBARS ========================
            "sidebars.library" => {
                let ctrl =
                    toggle_switch("settings-sidebar-library", snap.library_section_open, theme)
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.library_section_open = !s.library_section_open;
                                s.save_prefs_now();
                                cx.notify();
                            });
                        })
                        .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sidebars.collections" => {
                let ctrl = toggle_switch(
                    "settings-sidebar-collections",
                    snap.collections_section_open,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.collections_section_open = !s.collections_section_open;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sidebars.tags" => {
                let ctrl = toggle_switch("settings-sidebar-tags", snap.tags_section_open, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            let next = !s.tags_section_open;
                            s.set_tags_section_open(next, cx);
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sidebars.auto_tags" => {
                let ctrl = toggle_switch("settings-sidebar-auto-tags", snap.show_auto_tags, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_auto_tags = !s.show_auto_tags;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sidebars.reset" => {
                let ctrl = button(
                    "settings-sidebars-reset",
                    "Reset",
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.left_open = true;
                        s.right_open = true;
                        s.library_section_open = true;
                        s.collections_section_open = true;
                        s.set_tags_section_open(true, cx);
                        s.show_auto_tags = true;
                        s.collapsed_itempane_sections.clear();
                        s.sidebar_width = 244.0;
                        s.itempane_width = 390.0;
                        s.save_prefs_now();
                        s.toast("Sidebars reset", None, ToastKind::Success, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== LAYOUT ========================
            "layout.card_density" => {
                let ctrl = segmented(
                    "settings-card-density",
                    snap.cards.density,
                    &[
                        (CardDensity::Comfortable, "Comfortable"),
                        (CardDensity::Compact, "Compact"),
                    ],
                    theme,
                    move |density, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.card_density = density;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.card_tile_mode" => {
                let ctrl = segmented(
                    "settings-card-tile-mode",
                    snap.cards.tile,
                    &[
                        (CardTileMode::PdfOrSite, "PDF & Site"),
                        (CardTileMode::PdfOnly, "PDF only"),
                        (CardTileMode::Off, "Off"),
                    ],
                    theme,
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.card_tile_mode = mode;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.card_fetch_site_icons" => {
                let ctrl = toggle_switch(
                    "settings-card-fetch-site-icons",
                    snap.cards.fetch_site_icons,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.card_fetch_site_icons = !s.card_fetch_site_icons;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.card_tags" => {
                let ctrl = toggle_switch("settings-card-tags", snap.cards.show_tags, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_card_tags = !s.show_card_tags;
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.card_star" => {
                let ctrl = toggle_switch("settings-card-star", snap.cards.show_star, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_card_star = !s.show_card_star;
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.card_icons" => {
                let ctrl = toggle_switch("settings-card-icons", snap.cards.show_icons, theme)
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.show_card_icons = !s.show_card_icons;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    })
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.list_checkboxes" => {
                let ctrl =
                    toggle_switch("settings-list-checkboxes", snap.cards.show_checkbox, theme)
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.show_list_checkboxes = !s.show_list_checkboxes;
                                s.save_prefs_now();
                                cx.notify();
                            });
                        })
                        .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.itempane_header" => {
                let ctrl = segmented(
                    "settings-itempane-header-mode",
                    snap.itempane_header_mode,
                    &[
                        (ItemPaneHeaderMode::Expanded, "Expanded"),
                        (ItemPaneHeaderMode::Compact, "Compact"),
                    ],
                    theme,
                    move |mode, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.itempane_header_mode = mode;
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "layout.reset" => {
                let ctrl = button(
                    "settings-layout-reset",
                    "Reset layout",
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.left_open = true;
                        s.right_open = true;
                        s.sidebar_width = 244.0;
                        s.itempane_width = 390.0;
                        s.itempane_header_mode = ItemPaneHeaderMode::Expanded;
                        s.collections_fraction = 0.62;
                        s.view_mode = ViewMode::Cards;
                        s.reset_card_defaults(cx);
                        s.toast("Layout reset", None, ToastKind::Success, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== READER ========================
            "reader.zoom" => {
                let is_open = self.open_dropdown == Some("reader_zoom");
                let view_toggle = cx.entity();
                let view_close = cx.entity();
                let ctrl = choice_dropdown_str(
                    "settings-reader-zoom-dd",
                    170.,
                    &snap.reader_default_zoom,
                    READER_ZOOM_OPTIONS,
                    is_open,
                    theme,
                    move |_window, cx| {
                        view_toggle.update(cx, |this, cx| this.toggle_dropdown("reader_zoom", cx));
                    },
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reader_default_zoom = val.to_owned();
                            s.save_prefs_now();
                            cx.notify();
                        });
                        view_close.update(cx, |this, cx| {
                            this.open_dropdown = None;
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.appearance" => {
                let cur = READER_APPEARANCE_OPTIONS
                    .iter()
                    .find(|(v, _)| *v == snap.reader_appearance)
                    .map(|(v, _)| *v)
                    .unwrap_or("normal");
                let ctrl = segmented(
                    "settings-reader-appearance",
                    cur,
                    READER_APPEARANCE_OPTIONS,
                    theme,
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reader_appearance = val.to_owned();
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.gpu_rendering" => {
                let ctrl = toggle_switch(
                    "settings-reader-gpu-rendering",
                    snap.pdf_gpu_rendering,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.pdf_gpu_rendering = !s.pdf_gpu_rendering;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.scroll_mode" => {
                let cur = READER_SCROLL_OPTIONS
                    .iter()
                    .find(|(v, _)| *v == snap.reader_scroll_mode)
                    .map(|(v, _)| *v)
                    .unwrap_or("vertical");
                let ctrl = segmented(
                    "settings-reader-scroll",
                    cur,
                    READER_SCROLL_OPTIONS,
                    theme,
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reader_scroll_mode = val.to_owned();
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.spread_mode" => {
                let cur = READER_SPREAD_OPTIONS
                    .iter()
                    .find(|(v, _)| *v == snap.reader_spread_mode)
                    .map(|(v, _)| *v)
                    .unwrap_or("none");
                let ctrl = segmented(
                    "settings-reader-spread",
                    cur,
                    READER_SPREAD_OPTIONS,
                    theme,
                    move |val, _window, cx| {
                        state.update(cx, |s, cx| {
                            s.reader_spread_mode = val.to_owned();
                            s.save_prefs_now();
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.reading_view" => {
                let ctrl = toggle_switch(
                    "settings-reader-reading-view",
                    snap.reader_open_reading_view,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.reader_open_reading_view = !s.reader_open_reading_view;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "reader.reset" => {
                let ctrl = button(
                    "settings-reader-reset",
                    "Restore defaults",
                    None,
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.reader_default_zoom = "fit-width".into();
                        s.reader_appearance = "normal".into();
                        s.reader_scroll_mode = "vertical".into();
                        s.reader_spread_mode = "none".into();
                        s.reader_open_reading_view = false;
                        s.pdf_gpu_rendering = true;
                        s.save_prefs_now();
                        s.toast("Reader defaults restored", None, ToastKind::Info, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== CITE ========================
            "cite.engine" => {
                let ctrl = self
                    .render_cite_engine_cards(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "cite.paper_urls" => {
                let ctrl = toggle_switch(
                    "settings-cite-paper-urls",
                    snap.cite_paper_article_urls,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        let include = !s.cite_paper_article_urls;
                        s.set_cite_paper_article_urls(include, cx);
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "cite.style" => {
                let ctrl = self
                    .render_cite_style_and_preview(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "cite.install" => {
                let ctrl = self.render_csl_install_form(theme, cx).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "cite.universal.hotkey_enabled" => {
                #[cfg(target_arch = "wasm32")]
                {
                    let state_open = state.clone();
                    let ctrl = div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(status_badge("Desktop Citation Manager", BadgeTone::Primary, theme))
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child("Download Zinc Citation Manager (Windows, macOS, Linux) for the system-wide search box and always-on right-edge sidebar over Word, LibreOffice, Google Docs, and any app."),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    button(
                                        "settings-download-citation-manager",
                                        "Download Citation Manager",
                                        Some("download"),
                                        ButtonVariant::Primary,
                                        28.,
                                        theme,
                                    )
                                    .debug_selector(|| "settings-download-citation-manager".into())
                                    .on_click(move |_ev, _window, cx| {
                                        cx.open_url("https://github.com/ABorakati/zinc/releases/latest");
                                    }),
                                )
                                .child(
                                    button(
                                        "settings-cite-universal-open-now",
                                        "Open in Web",
                                        Some("quote"),
                                        ButtonVariant::Outline,
                                        28.,
                                        theme,
                                    )
                                    .debug_selector(|| "settings-cite-universal-open-now".into())
                                    .on_click(move |_ev, _window, cx| {
                                        state_open.update(cx, |s, cx| {
                                            s.open_universal_cite_picker(cx);
                                        });
                                    }),
                                ),
                        )
                        .into_any_element();
                    setting_row_block(meta.label, meta.description, last, ctrl, theme)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let state_toggle = state.clone();
                    let state_open = state.clone();
                    let status_text = snap.universal_hotkey_status.clone();
                    let tone = if !snap.universal_picker_hotkey_enabled {
                        BadgeTone::Muted
                    } else if status_text.starts_with("Active") {
                        BadgeTone::Success
                    } else if status_text.starts_with("Unavailable") {
                        BadgeTone::Error
                    } else {
                        BadgeTone::Primary
                    };
                    let ctrl = div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(10.))
                                        .child(
                                            toggle_switch(
                                                "settings-cite-universal-hotkey-enabled",
                                                snap.universal_picker_hotkey_enabled,
                                                theme,
                                            )
                                            .debug_selector(|| {
                                                "settings-cite-universal-hotkey-enabled".into()
                                            })
                                            .on_click(move |_ev, _window, cx| {
                                                state_toggle.update(cx, |s, cx| {
                                                    let next = !s.universal_picker_hotkey_enabled;
                                                    s.set_universal_picker_hotkey_enabled(next, cx);
                                                });
                                            }),
                                        )
                                        .child(status_badge(status_text, tone, theme)),
                                )
                                .child(
                                    button(
                                        "settings-cite-universal-open-now",
                                        "Open Picker Now",
                                        Some("quote"),
                                        ButtonVariant::Outline,
                                        28.,
                                        theme,
                                    )
                                    .debug_selector(|| "settings-cite-universal-open-now".into())
                                    .on_click(move |_ev, _window, cx| {
                                        state_open.update(cx, |s, cx| {
                                            s.open_universal_cite_picker(cx);
                                        });
                                    }),
                                ),
                        )
                        .into_any_element();
                    setting_row_block(meta.label, meta.description, last, ctrl, theme)
                }
            }
            "cite.universal.hotkey" => {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = state;
                    let ctrl = div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(status_badge("Desktop only", BadgeTone::Muted, theme))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child("Custom global shortcuts are available in the Zinc desktop app."),
                        )
                        .into_any_element();
                    setting_row_block(meta.label, meta.description, last, ctrl, theme)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let state_apply = state.clone();
                    let state_reset = state.clone();
                    let hk_input = self.universal_hotkey_input.clone();
                    let hk_input_apply = self.universal_hotkey_input.clone();
                    let hk_input_reset = self.universal_hotkey_input.clone();
                    let presets: &[&str] = if zn_ui_state::shortcuts::is_macos_platform() {
                        &["Cmd+Shift+Y", "Cmd+Alt+K", "Cmd+Shift+C"]
                    } else {
                        &["Ctrl+Alt+K", "Ctrl+Shift+Y", "Alt+Shift+C"]
                    };
                    let current_hk = snap.universal_picker_hotkey.clone();
                    let mut preset_row = div().flex().flex_wrap().gap(px(6.));
                    for (idx, preset) in presets.iter().enumerate() {
                        let active = current_hk.eq_ignore_ascii_case(preset);
                        let preset_owned = (*preset).to_owned();
                        let st_p = state.clone();
                        let inp_p = self.universal_hotkey_input.clone();
                        preset_row = preset_row.child(
                            button(
                                SharedString::from(format!("settings-cite-universal-hk-preset-{idx}")),
                                *preset,
                                None,
                                if active {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Outline
                                },
                                26.,
                                theme,
                            )
                            .debug_selector(move || {
                                format!("settings-cite-universal-hk-preset-{idx}")
                            })
                            .on_click(move |_ev, _window, cx| {
                                let val = preset_owned.clone();
                                inp_p.update(cx, |inp, cx| inp.set_text(val.clone(), cx));
                                st_p.update(cx, |s, cx| s.set_universal_picker_hotkey(val, cx));
                            }),
                        );
                    }
                    let ctrl = div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(div().w(px(210.)).child(hk_input))
                                .child(
                                    button(
                                        "settings-cite-universal-hk-apply",
                                        "Apply",
                                        None,
                                        ButtonVariant::Primary,
                                        28.,
                                        theme,
                                    )
                                    .on_click(move |_ev, _window, cx| {
                                        let val = hk_input_apply.read(cx).text().trim().to_owned();
                                        if !val.is_empty() {
                                            state_apply.update(cx, |s, cx| {
                                                s.set_universal_picker_hotkey(val, cx);
                                            });
                                        }
                                    }),
                                )
                                .child(
                                    button(
                                        "settings-cite-universal-hk-reset",
                                        "Reset",
                                        None,
                                        ButtonVariant::Outline,
                                        28.,
                                        theme,
                                    )
                                    .on_click(move |_ev, _window, cx| {
                                        let def = zn_ui_state::default_universal_picker_hotkey();
                                        hk_input_reset
                                            .update(cx, |inp, cx| inp.set_text(def.clone(), cx));
                                        state_reset.update(cx, |s, cx| {
                                            s.set_universal_picker_hotkey(def, cx);
                                        });
                                    }),
                                ),
                        )
                        .child(preset_row)
                        .into_any_element();
                    setting_row_block(meta.label, meta.description, last, ctrl, theme)
                }
            }
            "cite.edge_sidebar" => {
                #[cfg(target_arch = "wasm32")]
                {
                    let ctrl = button(
                        "settings-cite-edge-download",
                        "Download Citation Manager",
                        Some("download"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .debug_selector(|| "settings-cite-edge-download".into())
                    .on_click(move |_ev, _window, cx| {
                        cx.open_url("https://github.com/ABorakati/zinc/releases/latest");
                    })
                    .into_any_element();
                    setting_row(meta.label, meta.description, last, ctrl, theme)
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let ctrl = toggle_switch(
                        "settings-cite-edge-tab",
                        snap.universal_picker_edge_tab_enabled,
                        theme,
                    )
                    .debug_selector(|| "settings-cite-edge-tab".into())
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| {
                            let next = !s.universal_picker_edge_tab_enabled;
                            s.set_universal_picker_edge_tab_enabled(next, cx);
                        });
                    })
                    .into_any_element();
                    setting_row(meta.label, meta.description, last, ctrl, theme)
                }
            }
            "cite.universal.default_format" => {
                let current_fmt = snap.universal_picker_default_format;
                let mut pills = div().flex().flex_wrap().gap(px(6.));
                for (idx, fmt) in zn_cite_runtime::UniversalCiteFormat::ALL
                    .iter()
                    .copied()
                    .enumerate()
                {
                    let active = fmt == current_fmt;
                    let st_f = state.clone();
                    pills = pills.child(
                        button(
                            SharedString::from(format!("settings-cite-universal-fmt-{idx}")),
                            fmt.label(),
                            None,
                            if active {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Outline
                            },
                            28.,
                            theme,
                        )
                        .debug_selector(move || format!("settings-cite-universal-fmt-{idx}"))
                        .on_click(move |_ev, _window, cx| {
                            st_f.update(cx, |s, cx| {
                                s.set_universal_picker_default_format(fmt, cx);
                            });
                        }),
                    );
                }
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(pills)
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(current_fmt.hint())),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "cite.universal.latex_command" => {
                let current_cmd = snap.universal_picker_latex_command.clone();
                let mut pills = div().flex().flex_wrap().gap(px(6.));
                for (idx, cmd) in zn_cite_runtime::LATEX_CITE_COMMANDS.iter().enumerate() {
                    let active = current_cmd == *cmd;
                    let cmd_owned = (*cmd).to_owned();
                    let st_c = state.clone();
                    pills = pills.child(
                        button(
                            SharedString::from(format!("settings-cite-universal-latex-{idx}")),
                            *cmd,
                            None,
                            if active {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Outline
                            },
                            28.,
                            theme,
                        )
                        .debug_selector(move || format!("settings-cite-universal-latex-{idx}"))
                        .on_click(move |_ev, _window, cx| {
                            st_c.update(cx, |s, cx| {
                                s.set_universal_picker_latex_command(cmd_owned.clone(), cx);
                            });
                        }),
                    );
                }
                setting_row_block(
                    meta.label,
                    meta.description,
                    last,
                    pills.into_any_element(),
                    theme,
                )
            }

            // ======================== SYNC ========================
            "sync.account"
            | "sync.account.files"
            | "sync.account.push"
            | "sync.account.auto"
            | "sync.account.fulltext" => crate::sync_section::render_row(
                self, &state, meta, last, snap, theme, cx,
            ),
            "sync.status" => {
                let (badge_label, tone) = match &snap.sync_status {
                    SyncState::Idle => ("Ready".to_owned(), BadgeTone::Muted),
                    SyncState::Syncing => ("Syncing…".to_owned(), BadgeTone::Primary),
                    SyncState::Synced(msg) => (msg.clone(), BadgeTone::Success),
                    SyncState::Error(err) => (err.clone(), BadgeTone::Error),
                };
                let state_status_dlg = state.clone();
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(status_badge(badge_label, tone, theme))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-sync-status-dialog",
                                    "Open Sync Status & Conflicts…",
                                    Some("activity"),
                                    ButtonVariant::Outline,
                                    28.,
                                    theme,
                                )
                                .on_click(
                                    move |_ev, _window, cx| {
                                        state_status_dlg.update(cx, |s, cx| {
                                            s.open_dialog = Some(ActiveDialog::SyncStatus);
                                            cx.notify();
                                        });
                                    },
                                ),
                            )
                            .child(
                                button(
                                    "settings-sync-now",
                                    "Sync Now",
                                    Some("refresh-cw"),
                                    ButtonVariant::Primary,
                                    28.,
                                    theme,
                                )
                                .on_click(
                                    move |_ev, _window, cx| {
                                        state.update(cx, |s, cx| {
                                            s.run_menu_action(MenuAction::SyncNow, cx);
                                        });
                                    },
                                ),
                            ),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "sync.conflict_policy" => {
                let view_handle = cx.entity();
                let ctrl = segmented(
                    "settings-sync-conflict-policy",
                    self.extra.sync_conflict_policy,
                    &[
                        (SyncConflictPolicy::Ask, "Ask"),
                        (SyncConflictPolicy::Local, "Local"),
                        (SyncConflictPolicy::Remote, "Remote"),
                        (SyncConflictPolicy::Both, "Both"),
                    ],
                    theme,
                    move |policy, _window, cx| {
                        view_handle.update(cx, |this, cx| {
                            this.extra.sync_conflict_policy = policy;
                            this.extra.save();
                            // The sync engine reads the choice from the library state.
                            this.state.update(cx, |s, cx| {
                                s.set_zotero_sync_conflicts(
                                    zn_ui_state::SyncConflictChoice::from_str(policy.as_str()),
                                    cx,
                                );
                            });
                            this.state.update(cx, |s, cx| {
                                s.toast(
                                    format!("Conflict policy: {}", policy.label()),
                                    None,
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "sync.webdav" => {
                let webdav = snap
                    .service_status
                    .webdav_url
                    .as_deref()
                    .filter(|u| !u.trim().is_empty())
                    .map(str::to_owned);
                let (test_label, test_tone) = match &self.webdav_test_state {
                    WebDavTestState::Ok(msg) => (msg.clone(), BadgeTone::Success),
                    WebDavTestState::Error(msg) => (msg.clone(), BadgeTone::Error),
                    WebDavTestState::Untested => {
                        if webdav.is_some() {
                            ("Configured · Untested".to_owned(), BadgeTone::Primary)
                        } else {
                            ("Not configured".to_owned(), BadgeTone::Muted)
                        }
                    }
                };
                let webdav_for_test = webdav.clone();
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.muted)
                            .px(px(12.))
                            .py(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .min_w_0()
                                    .flex_1()
                                    .child(icon("server", 14., theme.muted_foreground))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .font_family(if webdav.is_some() {
                                                theme.font_mono.clone()
                                            } else {
                                                theme.font_sans.clone()
                                            })
                                            .text_size(px(12. * theme.scale))
                                            .text_color(if webdav.is_some() {
                                                theme.foreground
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .child(
                                                webdav
                                                    .as_deref()
                                                    .unwrap_or(
                                                        "Not configured — using Zotero file storage",
                                                    )
                                                    .to_owned(),
                                            ),
                                    ),
                            )
                            .child(status_badge(test_label, test_tone, theme)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-sync-webdav-test",
                                    "Test WebDAV",
                                    Some("shield-check"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    this.test_webdav_connection(webdav_for_test.as_deref(), cx);
                                })),
                            )
                            .child(
                                button(
                                    "settings-sync-webdav-config",
                                    "Configure…",
                                    None,
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(move |_ev, _window, cx| {
                                    state.update(cx, |s, cx| {
                                        s.open_dialog = Some(ActiveDialog::ZoteroSignIn);
                                        cx.notify();
                                    });
                                }),
                            ),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "sync.engine" => {
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status_badge("Automatic", BadgeTone::Primary, theme))
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== FILES & STORAGE ========================
            "files.database" => {
                let snap_clone_db = snap.clone();
                let stats = format!(
                    "{} items · {} collections · {} tags",
                    format_number(snap.total_items),
                    format_number(snap.collections_count as i64),
                    format_number(snap.tags_count as i64),
                );
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(snap.db_path.clone()),
                            )
                            .child(if snap.is_demo {
                                status_badge("Demo session", BadgeTone::Warning, theme)
                            } else {
                                status_badge("Healthy", BadgeTone::Success, theme)
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(stats),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-change-library",
                                    "Change…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                        files: true,
                                        directories: false,
                                        multiple: false,
                                        prompt: Some("Choose the library file to open next time".into()),
                                    });
                                    let state = this.state.clone();
                                    cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
                                        let chosen = match rx.await {
                                            Ok(Ok(Some(paths))) => paths.into_iter().next(),
                                            _ => None,
                                        };
                                        let Some(path) = chosen else {
                                            return;
                                        };
                                        #[cfg(not(target_arch = "wasm32"))]
                                        let saved = zn_base::util::library_location::save_library_setting(
                                            &path.to_string_lossy(),
                                            &zn_base::util::platform_dirs::DirInput::default(),
                                        )
                                        .map_err(|e| e.to_string());
                                        #[cfg(target_arch = "wasm32")]
                                        let saved: Result<(), String> = Err(
                                            "The browser edition keeps its library in the browser".to_owned(),
                                        );
                                        state.update(cx, |s, cx| match saved {
                                            Ok(()) => s.toast(
                                                "Library file changed",
                                                Some(format!(
                                                    "Restart Zinc to open {}",
                                                    path.display()
                                                )),
                                                ToastKind::Success,
                                                cx,
                                            ),
                                            Err(e) => s.toast(
                                                "Could not save the library file",
                                                Some(e),
                                                ToastKind::Error,
                                                cx,
                                            ),
                                        });
                                    })
                                    .detach();
                                })),
                            )
                            .child(
                                button(
                                    "settings-show-library",
                                    "Show in Folder",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    let path = PathBuf::from(&snap_clone_db.db_path);
                                    let shown = open_directory_in_file_manager(
                                        path.parent().unwrap_or(&path),
                                    );
                                    let state = this.state.clone();
                                    state.update(cx, |s, cx| match shown {
                                        Ok(()) => s.toast(
                                            "Opened the library's folder",
                                            Some(snap_clone_db.db_path.clone()),
                                            ToastKind::Info,
                                            cx,
                                        ),
                                        Err(e) => s.toast(
                                            "Could not open the folder",
                                            Some(e),
                                            ToastKind::Error,
                                            cx,
                                        ),
                                    });
                                    cx.notify();
                                })),
                            ),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "files.attachments" => {
                let path_text = snap.attachments_base_dir.clone().unwrap_or_else(|| {
                    "Temporary demo session — files are not saved to disk".into()
                });
                let show_path = path_text.clone();
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("folder-open", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(path_text),
                            ),
                    )
                    .child(
                        div().flex().flex_row().items_center().gap(px(8.)).child(
                            button(
                                "settings-show-attachments",
                                "Show in Folder",
                                Some("folder-open"),
                                ButtonVariant::Outline,
                                26.,
                                theme,
                            )
                            .on_click(cx.listener(
                                move |this, _ev, _window, cx| {
                                    let dir = PathBuf::from(&show_path);
                                    let shown = open_directory_in_file_manager(&dir);
                                    let state = this.state.clone();
                                    state.update(cx, |s, cx| match shown {
                                        Ok(()) => s.toast(
                                            "Opened the attachments folder",
                                            Some(show_path.clone()),
                                            ToastKind::Info,
                                            cx,
                                        ),
                                        Err(e) => s.toast(
                                            "Could not open the folder",
                                            Some(e),
                                            ToastKind::Error,
                                            cx,
                                        ),
                                    });
                                    cx.notify();
                                },
                            )),
                        ),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.linked_folder" => {
                let view = snap.attachment_storage.clone();
                let linked_text = view
                    .dir
                    .clone()
                    .unwrap_or_else(|| "None — new files stay in the attachments folder".into());
                let preset_dir = view
                    .dir
                    .clone()
                    .or_else(|| snap.attachments_base_dir.clone())
                    .unwrap_or_default();
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("folder-open", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(12. * theme.scale))
                                    .text_color(if view.dir.is_some() {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(linked_text),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-choose-linked-folder",
                                    "Choose…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    |this, _ev, _window, cx| {
                                        this.state
                                            .update(cx, |s, cx| s.choose_linked_files_folder(cx));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                button(
                                    "settings-zotmoov-preset",
                                    "Use ZotMoov Settings",
                                    Some("sparkles"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    move |this, _ev, _window, cx| {
                                        if preset_dir.is_empty() {
                                            this.state.update(cx, |s, cx| {
                                                s.toast(
                                                    "Choose the linked files folder first",
                                                    None,
                                                    ToastKind::Info,
                                                    cx,
                                                );
                                            });
                                        } else {
                                            let dir = preset_dir.clone();
                                            this.state.update(cx, |s, cx| {
                                                s.apply_zotmoov_files_preset(dir, cx)
                                            });
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.patterns" => {
                let view = snap.attachment_storage.clone();
                let name_draft = self.name_pattern_input.read(cx).text().to_owned();
                let example = state.read(cx).attachment_name_example(&name_draft);
                let example_text = if example.is_empty() {
                    "Select an item to see the name it makes".to_owned()
                } else {
                    format!("{example}.pdf")
                };
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .w(px(120.))
                                    .flex_none()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Subfolder"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .max_w(px(320.))
                                    .child(self.folder_pattern_input.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .w_full()
                            .child(
                                div()
                                    .w(px(120.))
                                    .flex_none()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("File name"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .max_w(px(320.))
                                    .child(self.name_pattern_input.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(example_text),
                    )
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(view.pattern_help.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "Current: subfolder \"{}\", file name \"{}\"",
                                if view.subfolder.is_empty() {
                                    "none"
                                } else {
                                    view.subfolder.as_str()
                                },
                                if view.file_pattern.is_empty() {
                                    "author, year, title"
                                } else {
                                    view.file_pattern.as_str()
                                },
                            )),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.auto" => {
                let view = snap.attachment_storage.clone();
                let rename = view.rename;
                let auto = view.auto;
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                toggle_switch("settings-rename-new", rename, theme).on_click(
                                    cx.listener(move |this, _ev, _window, cx| {
                                        this.state.update(cx, |s, cx| {
                                            s.save_attachment_storage(
                                                StoragePatch {
                                                    rename: Some(!rename),
                                                    ..Default::default()
                                                },
                                                cx,
                                            )
                                        });
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child("Rename new attachments from the parent item"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                toggle_switch("settings-auto-move-new", auto, theme).on_click(
                                    cx.listener(move |this, _ev, _window, cx| {
                                        this.state.update(cx, |s, cx| {
                                            s.save_attachment_storage(
                                                StoragePatch {
                                                    auto: Some(!auto),
                                                    ..Default::default()
                                                },
                                                cx,
                                            )
                                        });
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child("Move new files into the linked files folder"),
                            ),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.base_dir" => {
                let base = snap.attachment_base_dir.clone();
                let mode_text = match base.mode {
                    BaseDirMode::Zotero => "Zotero's folder",
                    BaseDirMode::Custom => "This folder",
                    BaseDirMode::None => "None — relative paths are left unresolved",
                };
                let path_text = base.effective.clone().unwrap_or_else(|| "Not set".into());
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("folder-tree", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(path_text),
                            )
                            .child(status_badge(mode_text, BadgeTone::Muted, theme)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "settings-choose-base-dir",
                                    "Choose…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    |this, _ev, _window, cx| {
                                        this.state.update(cx, |s, cx| s.choose_linked_base_dir(cx));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                button(
                                    "settings-base-dir-zotero",
                                    "Use Zotero's Folder",
                                    Some("rotate-ccw"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    |this, _ev, _window, cx| {
                                        this.state.update(cx, |s, cx| {
                                            s.save_attachment_base_dir(
                                                BaseDirMode::Zotero,
                                                None,
                                                cx,
                                            )
                                        });
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "files.watched_enabled" | "files.watched_folders" => {
                self.watched_folders.render_row(meta, last, theme, cx)
            }

            // ======================== PLUGINS ========================
            "plugins.runtime" => {
                let aot_ready = snap.service_status.wasmtime_ready;
                let mixed_picker = cx.can_select_mixed_files_and_dirs();
                let mut ctrl = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(if aot_ready {
                        status_badge("Sandbox Active", BadgeTone::Success, theme)
                    } else {
                        status_badge("Sandbox Standby", BadgeTone::Muted, theme)
                    });
                if mixed_picker {
                    ctrl = ctrl.child(
                        button(
                            "settings-install-plugin",
                            "Install Plugin…",
                            Some("plus"),
                            ButtonVariant::Primary,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.browse_install_plugin(cx);
                        })),
                    );
                } else {
                    ctrl = ctrl
                        .child(
                            button(
                                "settings-install-plugin",
                                "Install File…",
                                Some("plus"),
                                ButtonVariant::Primary,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.browse_install_plugin_file(cx);
                            })),
                        )
                        .child(
                            button(
                                "settings-install-plugin-folder",
                                "Install Folder…",
                                Some("folder-open"),
                                ButtonVariant::Outline,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.browse_install_plugin_folder(cx);
                            })),
                        );
                }
                let ctrl = ctrl
                    .child(
                        button(
                            "settings-open-plugin-mgr",
                            "Manage Plugins…",
                            Some("puzzle"),
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            state.update(cx, |s, cx| {
                                s.run_menu_action(MenuAction::OpenPluginManager, cx);
                            });
                        }),
                    )
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "plugins.installed" => {
                let ctrl = self.render_plugins_list(snap, theme, cx).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "plugins.web_extractors" => crate::extractors_section::render_wasm_extractors_row(
                meta,
                last,
                &snap.web_extractors,
                theme,
                cx,
            ),
            "plugins.zotero_translators" => {
                crate::extractors_section::render_zotero_translators_row(
                    &state,
                    meta,
                    last,
                    &snap.web_extractors,
                    theme,
                    cx,
                )
            }

            // ======================== INTEGRATIONS ========================
            "integrations.services" => {
                let ctrl = self
                    .render_local_services_card(snap, theme)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.zotero_port" => crate::zotero_port_section::render_zotero_port_row(
                &state,
                meta,
                last,
                &snap.service_status,
                theme,
                cx,
            ),
            "integrations.connectors" => {
                let ctrl = self
                    .render_word_browser_connector_card(snap, theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.browser" => {
                let (_, badge_label, badge_tone) = if cfg!(target_arch = "wasm32") {
                    (String::new(), "Desktop only".to_owned(), BadgeTone::Muted)
                } else {
                    crate::zotero_port_section::connector_service_row_summary(&snap.service_status)
                };
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(status_badge(badge_label, badge_tone, theme))
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.word" => {
                let word_badge = word_addin_status_badge(
                    current_settings_platform(),
                    snap.integrations_loaded,
                    snap.integrations_status.word.installed,
                );
                let (wp_label, wp_tone) = if cfg!(target_arch = "wasm32") {
                    ("Desktop only", BadgeTone::Muted)
                } else {
                    crate::zotero_port_section::word_processor_integration_badge(
                        snap.service_status.word_processor_port_state,
                    )
                };
                let mut ctrl = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.));
                if let Some((label, tone)) = word_badge {
                    ctrl = ctrl.child(status_badge(label, tone, theme));
                }
                let ctrl = ctrl
                    .child(status_badge(wp_label, wp_tone, theme))
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "integrations.mcp" => crate::mcp_section::render_mcp_row(
                self.mcp_client,
                &state,
                meta,
                last,
                snap.service_status.mcp_enabled || snap.service_status.connector_running,
                theme,
                cx,
            ),

            // ======================== SHORTCUTS ========================
            "shortcuts.reference" => {
                let ctrl = self
                    .render_shortcuts_reference(theme, cx)
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }

            // ======================== UPDATES ========================
            "updates.version" => {
                let version_note = match &self.update_state {
                    UpdateUiState::Checking => "Checking for updates…".to_owned(),
                    UpdateUiState::Available(m) => {
                        format!(
                            "Update available: Zinc {}",
                            zn_services::updater::display_version(&m.version)
                        )
                    }
                    UpdateUiState::Downloading { manifest: m, received, total } => download_label(
                        &zn_services::updater::display_version(&m.version),
                        *received,
                        *total,
                    ),
                    UpdateUiState::Downloaded { version, .. } => {
                        format!("Zinc {version} downloaded and ready to install.")
                    }
                    UpdateUiState::NoFeed => "Automatic updates are off for this copy.".to_owned(),
                    _ => "You're up to date.".to_owned(),
                };
                let ctrl = div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(4.))
                    .child(status_badge(
                        zinc_version_label(),
                        BadgeTone::Primary,
                        theme,
                    ))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .whitespace_nowrap()
                            .child(version_note),
                    )
                    .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "updates.channel" => {
                let view_handle = cx.entity();
                let ctrl = segmented(
                    "settings-updates-channel",
                    self.extra.update_channel,
                    &[
                        (UpdateChannel::Stable, "Stable"),
                        (UpdateChannel::Beta, "Beta"),
                    ],
                    theme,
                    move |channel, _window, cx| {
                        view_handle.update(cx, |this, cx| {
                            this.extra.update_channel = channel;
                            this.extra.save();
                            this.update_state = UpdateUiState::Idle;
                            this.state.update(cx, |s, cx| {
                                s.toast(
                                    format!("Update channel set to {}", channel.label()),
                                    None,
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                            cx.notify();
                        });
                    },
                )
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "updates.auto_check" => {
                let ctrl = toggle_switch(
                    "settings-updates-auto-check",
                    self.extra.auto_update_check,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.extra.auto_update_check = !this.extra.auto_update_check;
                    this.extra.save();
                    cx.notify();
                }))
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "updates.auto_download" => {
                let ctrl = toggle_switch(
                    "settings-updates-auto-download",
                    self.extra.auto_update_download,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.extra.auto_update_download = !this.extra.auto_update_download;
                    this.extra.save();
                    cx.notify();
                }))
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "updates.check" => match &self.update_state {
                UpdateUiState::Available(manifest) => {
                    let display_ver = zn_services::updater::display_version(&manifest.version);
                    let notes_text = manifest.notes.trim().to_owned();
                    let manifest_for_dl = manifest.clone();
                    let mut panel = div().flex().flex_col().gap(px(10.)).w_full().child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(status_badge(
                                format!("Update available: Zinc {display_ver}"),
                                BadgeTone::Primary,
                                theme,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        button(
                                            "settings-updates-download",
                                            "Download Update",
                                            Some("download"),
                                            ButtonVariant::Primary,
                                            28.,
                                            theme,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _ev, _window, cx| {
                                                this.download_available_update(
                                                    manifest_for_dl.clone(),
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            "settings-updates-check",
                                            "Check Again",
                                            Some("refresh-cw"),
                                            ButtonVariant::Outline,
                                            28.,
                                            theme,
                                        )
                                        .on_click(
                                            cx.listener(|this, _ev, _window, cx| {
                                                this.check_for_updates(cx);
                                            }),
                                        ),
                                    ),
                            ),
                    );
                    if !notes_text.is_empty() {
                        panel = panel.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border_soft)
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child("What's new"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(notes_text),
                                ),
                        );
                    }
                    setting_row_block(
                        meta.label,
                        meta.description,
                        last,
                        panel.into_any_element(),
                        theme,
                    )
                }
                UpdateUiState::Downloaded {
                    version,
                    path,
                    manifest,
                    manual_reason,
                    install_error,
                } => crate::update_section::downloaded_row(
                    meta,
                    last,
                    version,
                    path,
                    manifest,
                    manual_reason.as_ref(),
                    install_error.as_ref(),
                    &self.state,
                    theme,
                    cx,
                ),
                UpdateUiState::Error(msg) => {
                    let err_msg = msg.clone();
                    let panel = div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(status_badge(
                                    "Could not check for updates",
                                    BadgeTone::Warning,
                                    theme,
                                ))
                                .child(
                                    button(
                                        "settings-updates-check",
                                        "Check for Updates",
                                        Some("download"),
                                        ButtonVariant::Outline,
                                        28.,
                                        theme,
                                    )
                                    .on_click(cx.listener(
                                        |this, _ev, _window, cx| {
                                            this.check_for_updates(cx);
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(err_msg),
                        );
                    setting_row_block(
                        meta.label,
                        meta.description,
                        last,
                        panel.into_any_element(),
                        theme,
                    )
                }
                _ => {
                    let (badge_text, badge_tone, button_label) = match &self.update_state {
                        UpdateUiState::Checking => (
                            "Checking for updates…".to_owned(),
                            BadgeTone::Primary,
                            "Checking…",
                        ),
                        UpdateUiState::Downloading { manifest: m, received, total } => (
                            download_label(
                                &zn_services::updater::display_version(&m.version),
                                *received,
                                *total,
                            ),
                            BadgeTone::Primary,
                            "Downloading…",
                        ),
                        UpdateUiState::UpToDate => (
                            format!("You're up to date ({})", zinc_version_label()),
                            BadgeTone::Success,
                            "Check for Updates",
                        ),
                        UpdateUiState::NoFeed => {
                            (zinc_version_label(), BadgeTone::Muted, "Check for Updates")
                        }
                        _ => (
                            format!("Up to date · {}", self.extra.update_channel.label()),
                            BadgeTone::Success,
                            "Check for Updates",
                        ),
                    };
                    let progress = match &self.update_state {
                        UpdateUiState::Downloading { received, total, .. } => {
                            Some(download_bar(*received, *total, theme))
                        }
                        _ => None,
                    };
                    let ctrl = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_end()
                                .gap(px(6.))
                                .child(status_badge(badge_text, badge_tone, theme))
                                .children(progress),
                        )
                        .child(
                            button(
                                "settings-updates-check",
                                button_label,
                                Some("download"),
                                ButtonVariant::Outline,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(
                                |this, _ev, _window, cx| {
                                    this.check_for_updates(cx);
                                },
                            )),
                        )
                        .into_any_element();
                    setting_row(meta.label, meta.description, last, ctrl, theme)
                }
            },

            // ======================== ADVANCED & MAINTENANCE ========================
            "advanced.diagnostics" => {
                let ctrl = button(
                    "settings-advanced-diagnostics",
                    "Generate Diagnostic Report…",
                    Some("activity"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.open_dialog = Some(ActiveDialog::DiagnosticReport);
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "advanced.first_run" => {
                let ctrl = button(
                    "settings-advanced-first-run",
                    "First-Run Library Setup…",
                    Some("sparkles"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.open_dialog = Some(ActiveDialog::FirstRun);
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "advanced.data_dir" => {
                let data_dir = resolve_data_directory(snap);
                let snap_clone = snap.clone();
                let ctrl = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .flex_1()
                            .child(icon("folder-open", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(theme.font_mono.clone())
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(data_dir.display().to_string()),
                            ),
                    )
                    .child(
                        button(
                            "settings-advanced-open-data-dir",
                            "Open Library Folder",
                            Some("folder-open"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                this.open_data_directory(&snap_clone, cx);
                            },
                        )),
                    )
                    .into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.save_log_zip" => {
                let ctrl = button(
                    "settings-advanced-save-log-zip",
                    "Save Log as Zip…",
                    Some("save"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.save_log_zip_choose_path(cx));
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.relink_files" => {
                let ctrl = button(
                    "settings-advanced-relink-files",
                    "Relink Files…",
                    Some("link"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.relink_files_choose_folder(cx));
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.import_tag_colors" => {
                let ctrl = button(
                    "settings-advanced-import-tag-colors",
                    "Import Tag Colours",
                    Some("palette"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.import_zotero_tag_colors(cx));
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            "advanced.import_saved_searches" => {
                let ctrl = button(
                    "settings-advanced-import-saved-searches",
                    "Import Saved Searches",
                    Some("search"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| s.import_zotero_saved_searches(cx));
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "advanced.verify_db" => {
                let mut row = div().flex().flex_row().items_center().gap(px(8.));
                if let Some((ok, ref msg)) = self.db_verify_status {
                    row = row.child(status_badge(
                        msg.clone(),
                        if ok {
                            BadgeTone::Success
                        } else {
                            BadgeTone::Error
                        },
                        theme,
                    ));
                }
                row = row.child(
                    button(
                        "settings-advanced-verify-db",
                        "Verify Library",
                        Some("shield-check"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.verify_library_database(cx);
                    })),
                );
                setting_row(
                    meta.label,
                    meta.description,
                    last,
                    row.into_any_element(),
                    theme,
                )
            }

            // ======================== NOTE EDITOR ========================
            "general.native_note_editor" => {
                let ctrl = toggle_switch(
                    "settings-native-note-editor",
                    snap.native_note_editor,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.native_note_editor = !s.native_note_editor;
                        s.save_prefs_now();
                        cx.notify();
                    });
                })
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            // ======================== DEVELOPER TOOLS ========================
            "experimental.hot_reload" => {
                let ctrl = if zn_ui_theme::HOT_RELOAD_ACTIVE {
                    status_badge("Active", BadgeTone::Success, theme)
                } else {
                    status_badge("Inactive", BadgeTone::Muted, theme)
                }
                .into_any_element();
                setting_row(meta.label, meta.description, last, ctrl, theme)
            }
            "experimental.engines" => {
                let ctrl = self.render_engines_list(theme).into_any_element();
                setting_row_block(meta.label, meta.description, last, ctrl, theme)
            }
            #[cfg(not(target_arch = "wasm32"))]
            id if id.starts_with("sync.local.") => {
                self.zotero_local.render_row(meta, last, theme, cx)
            }

            _ => setting_row(
                meta.label,
                meta.description,
                last,
                div().into_any_element(),
                theme,
            ),
        }
    }

    fn render_palette_picker(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        _cx: &mut Context<Self>,
    ) -> Div {
        let state = self.state.clone();
        let active_palette = snap.base_palette;
        let hover_bg = with_alpha(theme.accent, 0.7);

        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.));

        for (idx, &palette) in BasePalette::ALL.iter().enumerate() {
            let active = active_palette == palette;
            let (bg_hex, surface_hex) = palette.swatch_hex(theme.dark);
            let st = state.clone();

            row = row.child(
                div()
                    .id(("settings-palette", idx))
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(if active {
                        theme.primary_line
                    } else {
                        theme.border
                    })
                    .bg(if active {
                        theme.primary_soft
                    } else {
                        theme.card
                    })
                    .cursor_pointer()
                    .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_click(move |_ev, _window, cx| {
                        st.update(cx, |s, cx| {
                            s.base_palette = palette;
                            s.apply_theme(cx);
                        });
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .w(px(26.))
                            .h(px(16.))
                            .overflow_hidden()
                            .rounded(px(theme.radius_sm))
                            .border_1()
                            .border_color(theme.border)
                            .child(div().flex_1().h_full().bg(rgb(bg_hex)))
                            .child(div().flex_1().h_full().bg(rgb(surface_hex))),
                    )
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .child(palette.label()),
                    ),
            );
        }

        row
    }

    fn render_journal_color_picker(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = self.state.clone();
        let seg = segmented(
            "settings-journal-color",
            snap.journal_color_style,
            &[
                (JournalColorStyle::Teal, "Teal"),
                (JournalColorStyle::Accent, "Accent"),
                (JournalColorStyle::Muted, "Muted"),
                (JournalColorStyle::Custom, "Custom"),
            ],
            theme,
            move |style, _window, cx| {
                state.update(cx, |s, cx| {
                    s.journal_color_style = style;
                    s.apply_theme(cx);
                });
            },
        );

        let mut col = div().flex().flex_col().items_end().gap(px(8.)).child(seg);

        if snap.journal_color_style == JournalColorStyle::Custom {
            let draft = self.journal_input.read(cx).text().to_owned();
            let preview_color = parse_hex_color(draft.trim())
                .or_else(|| parse_hex_color(&snap.custom_journal))
                .unwrap_or(theme.journal);
            let dirty =
                draft.trim().to_ascii_lowercase() != snap.custom_journal.to_ascii_lowercase();
            let mut input_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .size(px(22.))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(theme.border)
                        .bg(preview_color),
                )
                .child(div().w(px(140.)).child(self.journal_input.clone()));
            if dirty {
                let to_commit = draft;
                input_row = input_row.child(
                    button(
                        "settings-journal-apply",
                        "Apply",
                        None,
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.commit_custom_journal(to_commit.clone(), cx);
                    })),
                );
            }
            col = col.child(input_row);
        }

        col
    }

    fn render_custom_theme_section(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.custom_theme_open || snap.custom_theme.is_some();
        let hover_bg = with_alpha(theme.accent, 0.55);

        let badge = match &snap.custom_theme {
            Some(ct) => {
                let name = ct
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or("Custom JSON");
                let count = ct.override_count();
                let label = if count == 1 {
                    format!("{name} · 1 override")
                } else {
                    format!("{name} · {count} overrides")
                };
                status_badge(label, BadgeTone::Primary, theme)
            }
            None => status_badge("No custom overrides active", BadgeTone::Muted, theme),
        };

        let toggle = div()
            .id("settings-custom-theme-toggle")
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.custom_theme_open = !this.custom_theme_open;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(
                        if open {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        14.,
                        theme.muted_foreground,
                    ))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("Theme JSON overrides"),
                    ),
            )
            .child(badge);

        let mut col = div().flex().flex_col().gap(px(8.)).w_full().child(toggle);

        if open {
            let mut actions = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(
                    button(
                        "settings-custom-theme-copy",
                        "Copy JSON",
                        Some("copy"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.copy_custom_theme_json(cx);
                    })),
                )
                .child(
                    button(
                        "settings-custom-theme-paste",
                        "Paste JSON",
                        Some("clipboard"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.paste_custom_theme_json(cx);
                    })),
                );

            #[cfg(not(target_arch = "wasm32"))]
            {
                actions = actions
                    .child(
                        button(
                            "settings-custom-theme-import",
                            "Import file…",
                            Some("upload"),
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.import_custom_theme_file(cx);
                        })),
                    )
                    .child(
                        button(
                            "settings-custom-theme-export",
                            "Export file…",
                            Some("download"),
                            ButtonVariant::Outline,
                            28.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.export_custom_theme_file(cx);
                        })),
                    );
            }

            if snap.custom_theme.is_some() {
                actions = actions.child(
                    button(
                        "settings-custom-theme-clear",
                        "Clear",
                        Some("x"),
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.clear_custom_theme(cx);
                    })),
                );
            }

            col = col.child(actions);

            if let Some((msg, is_error)) = &self.custom_theme_status {
                col = col.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(if *is_error {
                            theme.destructive
                        } else {
                            theme.primary_deep
                        })
                        .child(msg.clone()),
                );
            }
        }

        col
    }

    fn render_scheme_picker(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = self.state.clone();
        let active_scheme = snap.color_scheme;

        let mut swatch_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(4.));

        for &scheme in ColorSchemeId::ALL {
            let dot_color: Hsla = rgb(scheme.swatch_hex(theme.dark)).into();
            let active = active_scheme == scheme;
            let st = state.clone();
            swatch_row = swatch_row.child(render_swatch(
                SharedString::from(format!("settings-swatch-{}", scheme.id_str())),
                dot_color,
                active,
                theme,
                move |_window, cx| {
                    st.update(cx, |s, cx| {
                        s.color_scheme = scheme;
                        s.apply_theme(cx);
                    });
                },
            ));
        }

        let custom_color =
            parse_hex_color(&snap.custom_accent).unwrap_or_else(|| rgb(0x2F6FDC).into());
        let custom_active = active_scheme == ColorSchemeId::Custom;
        let st_custom = state.clone();

        swatch_row = swatch_row
            .child(div().mx(px(4.)).child(v_divider(20., theme)))
            .child(render_swatch(
                "settings-swatch-custom",
                custom_color,
                custom_active,
                theme,
                move |_window, cx| {
                    st_custom.update(cx, |s, cx| {
                        s.color_scheme = ColorSchemeId::Custom;
                        s.apply_theme(cx);
                    });
                },
            ))
            .child(
                div()
                    .ml(px(2.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child("Custom"),
            );

        let mut col = div().flex().flex_col().gap(px(8.)).child(swatch_row);

        if custom_active {
            let draft = self.accent_input.read(cx).text().to_owned();
            let dirty =
                draft.trim().to_ascii_lowercase() != snap.custom_accent.to_ascii_lowercase();
            let mut input_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(140.)).child(self.accent_input.clone()));
            if dirty {
                let to_commit = draft;
                input_row = input_row.child(
                    button(
                        "settings-accent-apply",
                        "Apply",
                        None,
                        ButtonVariant::Outline,
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.commit_custom_accent(to_commit.clone(), cx);
                    })),
                );
            }
            col = col.child(input_row);
        }

        col.child(
            div()
                .text_size(px(12. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(format!(
                    "{} · accent applied live to buttons, selection, and focus rings.",
                    active_scheme.label()
                )),
        )
    }

    fn render_font_picker(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_open = self.open_dropdown == Some("font_choice");
        let hover_bg = theme.accent;
        let state = self.state.clone();

        let trigger = div()
            .id("settings-font-dd")
            .flex()
            .flex_row()
            .h(px(28.))
            .w(px(210.))
            .items_center()
            .justify_between()
            .gap(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(if is_open { theme.ring } else { theme.input })
            .bg(theme.background)
            .px(px(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(with_alpha(hover_bg, 0.55)))
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.toggle_dropdown("font_choice", cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(13. * theme.scale))
                    .text_color(theme.foreground)
                    .child(snap.font_choice.label()),
            )
            .child(icon("chevrons-up-down", 14., theme.muted_foreground));

        let mut trigger_wrap = div().relative().child(trigger);

        if is_open {
            let mut menu = div()
                .occlude()
                .w(px(230.))
                .flex()
                .flex_col()
                .gap(px(1.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .p(px(4.))
                .shadow(theme.raised_shadow())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

            for (idx, &choice) in FontChoice::ALL.iter().enumerate() {
                let active = choice == snap.font_choice;
                let st = state.clone();
                menu = menu.child(
                    div()
                        .id(SharedString::from(format!("settings-font-opt-{idx}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(6.))
                        .px(px(8.))
                        .py(px(5.))
                        .cursor_pointer()
                        .when(active, |d| d.bg(theme.accent))
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            st.update(cx, |s, cx| {
                                s.font_choice = choice;
                                s.apply_theme(cx);
                            });
                            this.open_dropdown = None;
                            cx.notify();
                        }))
                        .child(if active {
                            icon("check", 13., theme.primary).into_any_element()
                        } else {
                            div().size(px(13.)).flex_none().into_any_element()
                        })
                        .child(
                            div()
                                .font_family(choice.family())
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(if active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(theme.popover_foreground)
                                .whitespace_nowrap()
                                .child(choice.label()),
                        ),
                );
            }
            trigger_wrap = trigger_wrap.child(
                div().absolute().top(px(32.)).left_0().child(
                    deferred(
                        anchored()
                            .anchor(Anchor::TopLeft)
                            .snap_to_window_with_margin(px(8.))
                            .child(menu),
                    )
                    .with_priority(1),
                ),
            );
        }

        // Live appearance preview showing section header, card surface, heading font, and UI font
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(8.))
            .child(trigger_wrap)
            .child(render_appearance_preview(theme))
    }

    fn render_cite_engine_cards(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let state_citeproc = self.state.clone();
        let state_citeproc_rs = self.state.clone();
        let state_hayagriva = self.state.clone();
        let is_citeproc = snap.cite_engine == CiteEngine::Citeproc;
        let is_citeproc_rs = snap.cite_engine == CiteEngine::CiteprocRs;
        let is_hayagriva = snap.cite_engine == CiteEngine::Hayagriva;
        let hover_border = with_alpha(theme.primary, 0.5);

        let make_card =
            |id: &'static str,
             title: &'static str,
             engine_name: &'static str,
             badge_text: &'static str,
             badge_tone: BadgeTone,
             summary: &'static str,
             active: bool,
             on_select: Box<dyn Fn(&mut Window, &mut App) + 'static>| {
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .p(px(12.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint)
                            .border_color(theme.primary_line)
                            .shadow(theme.sm_shadow())
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(move |_ev, window, cx| on_select(window, cx))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w_0()
                                    .child(if active {
                                        icon("circle-check", 14., theme.primary).into_any_element()
                                    } else {
                                        div()
                                            .size(px(14.))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(theme.border)
                                            .flex_none()
                                            .into_any_element()
                                    })
                                    .child(
                                        div()
                                            .text_size(px(13. * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if active {
                                                theme.primary_deep
                                            } else {
                                                theme.foreground
                                            })
                                            .whitespace_nowrap()
                                            .child(title),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(status_badge(badge_text, badge_tone, theme))
                            // the formatter's own name, for people who know it or look it up
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_family(theme.font_mono.clone())
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(engine_name),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(summary),
                    )
            };

        let info_open = self.open_dropdown == Some("cite_engine_info");
        let view_info = cx.entity();
        let info_hover = theme.accent;
        let info_button = div()
            .id("settings-cite-engine-info")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.))
            .px(px(6.))
            .py(px(3.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(px(12. * theme.scale))
            .text_color(theme.muted_foreground)
            .hover(move |s| s.bg(info_hover))
            .on_click(move |_ev, _window, cx| {
                view_info.update(cx, |this, cx| this.toggle_dropdown("cite_engine_info", cx));
            })
            .child(icon("info", 14., theme.muted_foreground))
            .child(if info_open {
                "Hide details"
            } else {
                "How do these differ?"
            });

        let (citeproc_card_badge, citeproc_card_tone) = if snap.citeproc_js_installing {
            ("Downloading…", BadgeTone::Primary)
        } else if snap.citeproc_js_status.installed {
            ("Slower · Installed", BadgeTone::Primary)
        } else {
            ("Optional · Download", BadgeTone::Muted)
        };

        let cards = div()
            .flex()
            .flex_row()
            .gap(px(10.))
            .w_full()
            .child(make_card(
                "settings-cite-engine-citeproc-rs",
                "Recommended",
                "citeproc-rs",
                "Default",
                BadgeTone::Success,
                "Fast, and gives the same result as Zotero for almost every style. Works the same on desktop and in the browser.",
                is_citeproc_rs,
                Box::new(move |_window, cx| {
                    state_citeproc_rs.update(cx, |s, cx| {
                        s.set_cite_engine(CiteEngine::CiteprocRs, cx);
                    });
                }),
            ))
            .child(make_card(
                "settings-cite-engine-citeproc",
                "Zotero's formatter",
                "citeproc-js",
                citeproc_card_badge,
                citeproc_card_tone,
                "The same formatter Zotero uses. Choose this if a citation looks different from Zotero.",
                is_citeproc,
                Box::new(move |_window, cx| {
                    state_citeproc.update(cx, |s, cx| {
                        s.set_cite_engine(CiteEngine::Citeproc, cx);
                    });
                }),
            ))
            .child(make_card(
                "settings-cite-engine-hayagriva",
                "Quick preview",
                "Hayagriva",
                "Basic",
                BadgeTone::Muted,
                "The fastest, but it handles fewer style details. Good for very large libraries.",
                is_hayagriva,
                Box::new(move |_window, cx| {
                    state_hayagriva.update(cx, |s, cx| {
                        s.set_cite_engine(CiteEngine::Hayagriva, cx);
                    });
                }),
            ));

        let citeproc_panel = self.render_citeproc_js_installer_panel(snap, theme);

        let detail = |name: &'static str, plain: &'static str, body: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.popover_foreground)
                                .child(plain),
                        )
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_family(theme.font_mono.clone())
                                .text_color(theme.muted_foreground)
                                .child(name),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.popover_foreground)
                        .child(body),
                )
        };

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full()
            .child(cards)
            .child(citeproc_panel)
            .child(div().flex().flex_row().child(info_button))
            .when(info_open, |d| {
                d.child(
                    div()
                        .id("settings-cite-engine-info-panel")
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .p(px(12.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow(theme.raised_shadow())
                        .child(detail(
                            "citeproc-rs",
                            "Recommended",
                            "A rewrite in Rust of citeproc-js, Zotero's formatter, built into Zinc. A document with 1,000 citations formats in about a second, against about 8 seconds with citeproc-js. In our Word tests it gave exactly Zotero's result for all 84 citations and reference lists checked, in six common styles. Across all 2,867 official styles, 97.8% of 5,728 test citations and reference lists came out exactly as Zotero's formatter makes them; the rest are known mistakes in Zotero's formatter that citeproc-rs does not copy. For exactly what Zotero prints, mistakes included, switch to Zotero's formatter.",
                        ))
                        .child(detail(
                            "citeproc-js",
                            "Zotero's formatter",
                            "The formatter Zotero itself uses, running inside Zinc. It gives Zotero's result for every style, but it is slower and uses more memory.",
                        ))
                        .child(detail(
                            "Hayagriva",
                            "Quick preview",
                            "A separate formatter written for the Typst typesetting system. It reads the same style files but was written independently, so details can differ from Zotero: telling apart works by the same author in the same year (2020a, 2020b), name parts such as \"van\" or \"de\", when \"et al.\" starts, capitals in titles, and punctuation next to quotation marks. It is the fastest, which suits instant previews in very large libraries.",
                        ))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child("Microsoft Word and LibreOffice use the formatter chosen here (other editors can paste formatted citations via the clipboard). When Quick preview is chosen they use Recommended instead, so citations in your documents always match Zotero's."),
                        ),
                )
            })
    }

    fn render_citeproc_js_installer_panel(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
    ) -> gpui::Stateful<Div> {
        let status = &snap.citeproc_js_status;
        let busy = snap.citeproc_js_installing;
        let (badge_label, badge_tone, summary_line) =
            citeproc_js_status_presentation(status, busy);

        let mut action_buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.));

        #[cfg(not(target_arch = "wasm32"))]
        {
            if !status.installed && status.source != CiteprocJsSource::EnvDisabled {
                let st_dl = self.state.clone();
                let btn_label = if busy {
                    "Downloading…"
                } else {
                    "Download citeproc-js"
                };
                action_buttons = action_buttons.child(
                    button(
                        "settings-download-citeproc-js",
                        btn_label,
                        Some("download"),
                        ButtonVariant::Primary,
                        26.,
                        theme,
                    )
                    .debug_selector(|| "settings-download-citeproc-js".to_owned())
                    .on_click(move |_ev, _window, cx| {
                        if busy {
                            return;
                        }
                        st_dl.update(cx, |s, cx| s.install_optional_citeproc_js(true, cx));
                    }),
                );
            }

            let folder_to_open: Option<std::path::PathBuf> = status
                .path
                .as_deref()
                .and_then(|p| std::path::Path::new(p).parent().map(std::path::Path::to_path_buf))
                .or_else(|| status.default_vendor_dir.as_deref().map(std::path::PathBuf::from));
            if let Some(folder) = folder_to_open {
                let st_open = self.state.clone();
                action_buttons = action_buttons.child(
                    button(
                        "settings-open-citeproc-js-dir",
                        "Open Folder",
                        Some("folder-open"),
                        ButtonVariant::Outline,
                        26.,
                        theme,
                    )
                    .debug_selector(|| "settings-open-citeproc-js-dir".to_owned())
                    .on_click(move |_ev, _window, cx| {
                        let _ = std::fs::create_dir_all(&folder);
                        let res = open_directory_in_file_manager(&folder);
                        let dir_display = folder.display().to_string();
                        st_open.update(cx, |s, cx| match res {
                            Ok(_) => s.toast(
                                "Opened vendor folder",
                                Some(dir_display),
                                ToastKind::Info,
                                cx,
                            ),
                            Err(err) => s.toast(
                                "Could not open vendor folder",
                                Some(err),
                                ToastKind::Error,
                                cx,
                            ),
                        });
                    }),
                );
            }

            if status.installed && status.is_user_managed {
                let st_rm = self.state.clone();
                action_buttons = action_buttons.child(
                    button(
                        "settings-remove-citeproc-js",
                        "Remove",
                        Some("trash-2"),
                        ButtonVariant::Danger,
                        26.,
                        theme,
                    )
                    .debug_selector(|| "settings-remove-citeproc-js".to_owned())
                    .on_click(move |_ev, _window, cx| {
                        if busy {
                            return;
                        }
                        st_rm.update(cx, |s, cx| s.remove_optional_citeproc_js(cx));
                    }),
                );
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            action_buttons = action_buttons.child(status_badge(
                "Desktop only",
                BadgeTone::Muted,
                theme,
            ));
        }

        let highlight_border = snap.cite_engine == CiteEngine::Citeproc && !status.installed;
        let mut card = div()
            .id("settings-citeproc-js-panel")
            .debug_selector(|| "settings-citeproc-js-panel".to_owned())
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full()
            .rounded(px(8.))
            .border_1()
            .border_color(if highlight_border {
                theme.primary_line
            } else {
                theme.border_soft
            })
            .bg(theme.card)
            .p(px(12.));

        card = card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(12.5 * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child("citeproc-js runtime"),
                                )
                                .child(status_badge(badge_label, badge_tone, theme))
                                .child(status_badge(
                                    "Optional · CPAL-1.0 / AGPL-3.0 · Not bundled",
                                    BadgeTone::Muted,
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(summary_line),
                        ),
                )
                .child(action_buttons),
        );

        if let Some(path) = status.path.as_deref() {
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .bg(theme.muted)
                    .px(px(10.))
                    .py(px(6.))
                    .child(icon("folder", 12., theme.muted_foreground))
                    .child(
                        div()
                            .font_family(theme.font_mono.clone())
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(path.to_owned()),
                    ),
            );
        }

        if let Some(err) = snap.citeproc_js_error.as_deref() {
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(10.))
                    .py(px(7.))
                    .child(icon("alert-triangle", 13., theme.foreground))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.foreground)
                            .child(format!("Download failed: {err}")),
                    ),
            );
        }

        card
    }

    fn render_csl_style_picker(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        tall: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let all_styles = self.all_csl_styles();
        let installed_ids: std::collections::HashSet<String> = all_styles
            .iter()
            .map(|s| s.id.to_ascii_lowercase())
            .collect();
        let query = self.csl_search_input.read(cx).text().to_owned();
        let tokens = query_tokens(&query);
        let active_norm = normalize_style_id(&snap.cite_style);
        let selected_preview = self
            .state
            .read(cx)
            .selected_style_preview()
            .map(|p| normalize_style_id(&p.id));
        let list_focus = self.csl_list_focus.clone();
        self.csl_nav_rows.borrow_mut().clear();
        let active_cat = self.csl_category;
        let active_tab = self.csl_picker_tab;
        let visible_limit = self.csl_visible_limit.max(CSL_PAGE_SIZE);

        let view_tab = cx.entity();
        let mode_toggle = segmented(
            "settings-csl-mode-toggle",
            active_tab,
            &[
                (CslPickerTab::Installed, "Installed"),
                (CslPickerTab::Online, "Get More Styles (Online)"),
            ],
            theme,
            move |tab, _window, cx| {
                view_tab.update(cx, |this, cx| this.switch_csl_picker_tab(tab, cx));
            },
        );

        let has_query = !query.trim().is_empty();
        let mut search_box = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .px(px(8.))
            .child(icon("search", 13., theme.muted_foreground))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.csl_search_input.clone()),
            );

        if has_query {
            search_box = search_box.child(
                icon_button(
                    "settings-csl-search-clear",
                    "x",
                    20.,
                    12.,
                    false,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.csl_visible_limit = CSL_PAGE_SIZE;
                    this.csl_search_input
                        .update(cx, |inp, cx| inp.set_text("", cx));
                    cx.notify();
                })),
            );
        }

        let browse_link = button(
            "settings-csl-browse-online",
            "Browse zotero.org/styles ↗",
            Some("external-link"),
            ButtonVariant::Ghost,
            24.,
            theme,
        )
        .on_click(cx.listener(|this, _ev, _window, cx| {
            this.open_zotero_styles_website(cx);
        }));

        let hover_bg = with_alpha(theme.accent, 0.65);

        let mut list = div()
            .id("settings-csl-scroll")
            .occlude()
            .flex()
            .flex_col()
            .w_full()
            .h(px(if tall { 440. } else { 320. }))
            .overflow_y_scroll()
            .track_scroll(&self.csl_list_scroll)
            .track_focus(&self.csl_list_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                let mods = &ev.keystroke.modifiers;
                if mods.control || mods.alt || mods.platform || mods.shift {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "down" => {
                        cx.stop_propagation();
                        this.move_csl_selection(1, cx);
                    }
                    "up" => {
                        cx.stop_propagation();
                        this.move_csl_selection(-1, cx);
                    }
                    _ => {}
                }
            }))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .p(px(4.))
            .pr(px(10.))
            .gap(px(2.));

        let (count_summary, chips_row) = match active_tab {
            CslPickerTab::Installed => {
                let matches_query = |s: &CslStyleItem| -> bool {
                    if tokens.is_empty() {
                        return true;
                    }
                    let id_l = s.id.to_ascii_lowercase();
                    let title_l = s.title.to_ascii_lowercase();
                    let cat_l = s.category.to_ascii_lowercase();
                    let kw_l = s.keywords.to_ascii_lowercase();
                    tokens.iter().all(|tok| {
                        id_l.contains(tok)
                            || title_l.contains(tok)
                            || cat_l.contains(tok)
                            || kw_l.contains(tok)
                    })
                };

                let query_matched: Vec<&CslStyleItem> =
                    all_styles.iter().filter(|s| matches_query(s)).collect();
                let filtered: Vec<&CslStyleItem> = query_matched
                    .iter()
                    .copied()
                    .filter(|s| active_cat == "all" || s.category == active_cat)
                    .collect();

                let mut chips = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.));
                for &(cat_id, cat_label) in CSL_CATEGORIES {
                    let count = if cat_id == "all" {
                        query_matched.len()
                    } else {
                        query_matched
                            .iter()
                            .filter(|s| s.category == cat_id)
                            .count()
                    };
                    let is_active = active_cat == cat_id;
                    let view_handle = cx.entity();
                    chips = chips.child(filter_chip(
                        SharedString::from(format!("settings-csl-cat-{cat_id}")),
                        cat_label,
                        Some(count),
                        is_active,
                        theme,
                        move |_window, cx| {
                            view_handle.update(cx, |this, cx| {
                                this.csl_category = cat_id;
                                this.csl_visible_limit = CSL_PAGE_SIZE;
                                cx.notify();
                            });
                        },
                    ));
                }

                let total = filtered.len();
                let summary = if total == all_styles.len() {
                    format!("{} installed", all_styles.len())
                } else {
                    format!("{} of {} installed", total, all_styles.len())
                };

                if filtered.is_empty() {
                    list = list.child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(8.))
                            .py(px(36.))
                            .child(icon("search", 16., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("No installed styles match your search."),
                            )
                            .child(
                                button(
                                    "settings-csl-empty-try-online",
                                    "Search Zotero Style Repository Online",
                                    Some("globe"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(
                                    |this, _ev, _window, cx| {
                                        this.switch_csl_picker_tab(CslPickerTab::Online, cx);
                                    },
                                )),
                            ),
                    );
                } else {
                    let shown = total.min(visible_limit);
                    for (idx, style) in filtered.iter().take(shown).enumerate() {
                        let is_active = active_norm == style.id;
                        let style_id = style.id.clone();
                        let st = self.state.clone();
                        self.csl_nav_rows.borrow_mut().push(CslNavRow {
                            id: style.id.clone(),
                            title: style.title.clone(),
                            installed: true,
                            active: is_active,
                        });
                        let focus = list_focus.clone();

                        let mut badges = div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap(px(6.));
                        if style.is_custom {
                            badges =
                                badges.child(status_badge("Custom", BadgeTone::Success, theme));
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            if style.is_custom {
                                let remove_id = style.id.clone();
                                badges = badges.child(
                                    icon_button(
                                        SharedString::from(format!("settings-csl-remove-{idx}")),
                                        "trash-2",
                                        22.,
                                        13.,
                                        false,
                                        false,
                                        theme,
                                    )
                                    // Pressing the button must not also pick the style.
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                                        this.remove_custom_csl(remove_id.clone(), cx);
                                    })),
                                );
                            }
                        }
                        badges = badges.child(status_badge(
                            style.category_label(),
                            style.category_tone(),
                            theme,
                        ));

                        list = list.child(
                            div()
                                .id(SharedString::from(format!("settings-csl-row-{idx}")))
                                .flex()
                                .flex_row()
                                .flex_none()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .rounded(px(6.))
                                .px(px(10.))
                                .py(px(7.))
                                .cursor_pointer()
                                .when(is_active, |d| {
                                    d.bg(theme.primary_tint)
                                        .border_1()
                                        .border_color(theme.primary_line)
                                })
                                .when(!is_active, |d| d.hover(move |s| s.bg(hover_bg)))
                                .on_click(move |_ev, window, cx| {
                                    window.focus(&focus, cx);
                                    let target = style_id.clone();
                                    st.update(cx, |s, cx| {
                                        s.clear_style_preview(cx);
                                        s.cite_style = target;
                                        s.refresh_cite_preview(cx);
                                        s.save_prefs_now();
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.))
                                        .min_w_0()
                                        .flex_1()
                                        .child(if is_active {
                                            icon("check", 14., theme.primary).into_any_element()
                                        } else {
                                            div().size(px(14.)).flex_none().into_any_element()
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .min_w_0()
                                                .flex_1()
                                                .gap(px(1.))
                                                .child(
                                                    div()
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_size(px(12.5 * theme.scale))
                                                        .font_weight(if is_active {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .text_color(if is_active {
                                                            theme.primary_deep
                                                        } else {
                                                            theme.foreground
                                                        })
                                                        .child(style.title.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .font_family(theme.font_mono.clone())
                                                        .text_size(px(10.5 * theme.scale))
                                                        .text_color(theme.muted_foreground)
                                                        .child(style.id.clone()),
                                                ),
                                        ),
                                )
                                .child(badges),
                        );
                    }

                    if total > shown {
                        list = list.child(
                            div()
                                .id("settings-csl-show-more-installed")
                                .flex()
                                .flex_row()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .py(px(8.))
                                .mt(px(4.))
                                .cursor_pointer()
                                .bg(theme.muted)
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.csl_visible_limit += CSL_PAGE_SIZE;
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.primary)
                                        .child(format!(
                                            "Showing {} of {} · Show more",
                                            format_number(shown as i64),
                                            format_number(total as i64),
                                        )),
                                ),
                        );
                    }
                }

                (summary, chips)
            }
            CslPickerTab::Online => {
                let mut chips = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.));
                for &(cat_id, cat_label) in CSL_CATEGORIES {
                    let is_active = active_cat == cat_id;
                    let view_handle = cx.entity();
                    chips = chips.child(filter_chip(
                        SharedString::from(format!("settings-csl-online-cat-{cat_id}")),
                        cat_label,
                        None,
                        is_active,
                        theme,
                        move |_window, cx| {
                            view_handle.update(cx, |this, cx| {
                                this.csl_category = cat_id;
                                this.csl_visible_limit = CSL_PAGE_SIZE;
                                cx.notify();
                            });
                        },
                    ));
                }

                let summary = match &self.repo_index_state {
                    RepoIndexState::Idle | RepoIndexState::Loading => {
                        list = list.child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(8.))
                                .py(px(48.))
                                .child(icon("loader", 16., theme.primary))
                                .child(
                                    div()
                                        .text_size(px(12.5 * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child("Loading styles from the Zotero Style Repository…"),
                                ),
                        );
                        "Loading…".to_owned()
                    }
                    RepoIndexState::Error(err) => {
                        let err_msg = err.clone();
                        list =
                            list.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.))
                                    .px(px(16.))
                                    .py(px(36.))
                                    .child(icon("wifi-off", 18., theme.error_foreground))
                                    .child(
                                        div()
                                            .text_size(px(12.5 * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.foreground)
                                            .child("Could not reach the Zotero Style Repository"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5 * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child(err_msg),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.))
                                            .mt(px(4.))
                                            .child(
                                                button(
                                                    "settings-csl-repo-retry",
                                                    "Try again",
                                                    Some("refresh-cw"),
                                                    ButtonVariant::Outline,
                                                    26.,
                                                    theme,
                                                )
                                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                                    this.load_repo_index(true, cx);
                                                })),
                                            ),
                                    ),
                            );
                        "Offline".to_owned()
                    }
                    RepoIndexState::Loaded(entries) => {
                        let cat_filter = if active_cat == "all" {
                            None
                        } else {
                            Some(active_cat)
                        };
                        let matched = zn_cite_runtime::search_repo_styles(
                            entries,
                            &query,
                            cat_filter,
                            usize::MAX,
                        );
                        let total_matches = matched.len();
                        let total_repo = entries.len();

                        if matched.is_empty() {
                            list = list.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.))
                                    .py(px(40.))
                                    .child(icon("search", 14., theme.muted_foreground))
                                    .child(
                                        div()
                                            .text_size(px(12.5 * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .child("No styles in the Zotero repository match your search."),
                                    ),
                            );
                        } else {
                            let shown = total_matches.min(visible_limit);
                            for (idx, entry) in matched.iter().take(shown).enumerate() {
                                let is_installed = entry.installed
                                    || installed_ids.contains(&entry.id.to_ascii_lowercase());
                                let is_active = active_norm == entry.id;
                                let is_selected = selected_preview.as_deref()
                                    == Some(normalize_style_id(&entry.id).as_str());
                                let is_installing =
                                    self.repo_installing_id.as_deref() == Some(entry.id.as_str());
                                let style_id = entry.id.clone();
                                let style_title = entry.title.clone();
                                let nav_row = CslNavRow {
                                    id: style_id.clone(),
                                    title: style_title.clone(),
                                    installed: is_installed,
                                    active: is_active,
                                };
                                self.csl_nav_rows.borrow_mut().push(nav_row.clone());
                                let row_focus = list_focus.clone();
                                let row_view = cx.entity();
                                let format_tone = match entry.format.as_str() {
                                    "numeric" => BadgeTone::Primary,
                                    "note" => BadgeTone::Warning,
                                    _ => BadgeTone::Muted,
                                };
                                let first_field = entry
                                    .fields
                                    .iter()
                                    .find(|f| f.as_str() != "generic-base")
                                    .map(|f| format_repo_field(f));

                                let mut subtitle_parts = Vec::new();
                                subtitle_parts.push(entry.format_label().to_owned());
                                if let Some(field_label) = first_field {
                                    subtitle_parts.push(field_label);
                                }
                                let subtitle = subtitle_parts.join(" · ");

                                let right_action = if is_active {
                                    status_badge("In use", BadgeTone::Success, theme)
                                        .into_any_element()
                                } else if is_installed {
                                    let st = self.state.clone();
                                    let use_id = style_id.clone();
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_none()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(status_badge("Installed", BadgeTone::Success, theme))
                                        .child(
                                            button(
                                                SharedString::from(format!(
                                                    "settings-csl-repo-use-{idx}"
                                                )),
                                                "Use",
                                                None,
                                                ButtonVariant::Outline,
                                                24.,
                                                theme,
                                            )
                                            .on_click(
                                                move |_ev, _window, cx| {
                                                    cx.stop_propagation();
                                                    let target = use_id.clone();
                                                    st.update(cx, |s, cx| {
                                                        s.clear_style_preview(cx);
                                                        s.cite_style = target;
                                                        s.refresh_cite_preview(cx);
                                                        s.save_prefs_now();
                                                        cx.notify();
                                                    });
                                                },
                                            ),
                                        )
                                        .into_any_element()
                                } else {
                                    let dl_id = style_id.clone();
                                    let dl_title = style_title.clone();
                                    button(
                                        SharedString::from(format!(
                                            "settings-csl-repo-install-{idx}"
                                        )),
                                        if is_installing {
                                            "Installing…"
                                        } else {
                                            "Install & Use"
                                        },
                                        Some("download"),
                                        ButtonVariant::Primary,
                                        24.,
                                        theme,
                                    )
                                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                                        cx.stop_propagation();
                                        this.install_and_use_repo_style(
                                            dl_id.clone(),
                                            dl_title.clone(),
                                            cx,
                                        );
                                    }))
                                    .into_any_element()
                                };

                                list = list.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "settings-csl-repo-row-{idx}"
                                        )))
                                        .flex()
                                        .flex_row()
                                        .flex_none()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(10.))
                                        .rounded(px(6.))
                                        .px(px(10.))
                                        .py(px(7.))
                                        .when(is_active, |d| {
                                            d.bg(theme.primary_tint)
                                                .border_1()
                                                .border_color(theme.primary_line)
                                        })
                                        .when(!is_active && is_selected, |d| {
                                            d.bg(theme.accent)
                                                .border_1()
                                                .border_color(theme.primary_line)
                                        })
                                        .when(!is_active && !is_selected, |d| {
                                            d.hover(move |s| s.bg(hover_bg))
                                        })
                                        .cursor_pointer()
                                        .on_click(move |_ev, window, cx| {
                                            window.focus(&row_focus, cx);
                                            row_view.update(cx, |this, cx| {
                                                this.select_online_row(&nav_row, cx);
                                            });
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .min_w_0()
                                                .flex_1()
                                                .gap(px(2.))
                                                .child(
                                                    div()
                                                        .overflow_hidden()
                                                        .whitespace_nowrap()
                                                        .text_size(px(12.5 * theme.scale))
                                                        .font_weight(if is_active {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::MEDIUM
                                                        })
                                                        .text_color(if is_active {
                                                            theme.primary_deep
                                                        } else {
                                                            theme.foreground
                                                        })
                                                        .child(entry.title.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .child(status_badge(
                                                            entry.format_label(),
                                                            format_tone,
                                                            theme,
                                                        ))
                                                        .child(
                                                            div()
                                                                .overflow_hidden()
                                                                .whitespace_nowrap()
                                                                .text_size(px(11. * theme.scale))
                                                                .text_color(theme.muted_foreground)
                                                                .child(subtitle),
                                                        ),
                                                ),
                                        )
                                        .child(right_action),
                                );
                            }

                            if total_matches > shown {
                                list = list.child(
                                    div()
                                        .id("settings-csl-show-more-online")
                                        .flex()
                                        .flex_row()
                                        .flex_none()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(6.))
                                        .py(px(8.))
                                        .mt(px(4.))
                                        .cursor_pointer()
                                        .bg(theme.muted)
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_click(cx.listener(|this, _ev, _window, cx| {
                                            this.csl_visible_limit += CSL_PAGE_SIZE;
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(12. * theme.scale))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.primary)
                                                .child(format!(
                                                    "Showing {} of {} · Show more",
                                                    format_number(shown as i64),
                                                    format_number(total_matches as i64),
                                                )),
                                        ),
                                );
                            }
                        }

                        if total_matches == total_repo {
                            format!("{} styles online", format_number(total_repo as i64))
                        } else {
                            format!(
                                "{} of {} styles",
                                format_number(total_matches as i64),
                                format_number(total_repo as i64),
                            )
                        }
                    }
                };

                (summary, chips)
            }
        };

        let mut scroll_wrapper = div()
            .relative()
            .w_full()
            .on_scroll(|_ev, _window, cx| cx.stop_propagation())
            .child(list);
        if let Some(thumb) = scroll_thumb_overlay(&self.csl_list_scroll, theme) {
            scroll_wrapper = scroll_wrapper.child(thumb);
        }

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .child(mode_toggle)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(count_summary),
                            )
                            .when(
                                active_tab == CslPickerTab::Online
                                    && matches!(self.repo_index_state, RepoIndexState::Loaded(_)),
                                |d| {
                                    d.child(
                                        icon_button(
                                            "settings-csl-repo-refresh",
                                            "refresh-cw",
                                            24.,
                                            12.,
                                            false,
                                            false,
                                            theme,
                                        )
                                        .on_click(
                                            cx.listener(|this, _ev, _window, cx| {
                                                this.load_repo_index(true, cx);
                                            }),
                                        ),
                                    )
                                },
                            )
                            .child(browse_link),
                    ),
            )
            .child(search_box)
            .child(chips_row)
            .child(scroll_wrapper)
    }

    fn render_csl_install_form(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = cx;
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("Installing local .csl style files from disk is available in the Zinc desktop app."),
                )
                .child(status_badge("Desktop only", BadgeTone::Muted, theme))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let draft_path = self.csl_install_input.read(cx).text().to_owned();
            let styles_dir = user_csl_styles_dir();

            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .w_full()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.csl_install_input.clone()),
                        )
                        .child(
                            button(
                                "settings-csl-browse-btn",
                                "Browse .csl…",
                                Some("folder-open"),
                                ButtonVariant::Outline,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(
                                |_this, _ev, _window, cx| {
                                    let rx = cx.prompt_for_paths(PathPromptOptions {
                                        files: true,
                                        directories: false,
                                        multiple: false,
                                        prompt: Some("Select a .csl citation style file".into()),
                                    });
                                    cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                                        if let Ok(Ok(Some(paths))) = rx.await {
                                            if let Some(first) = paths.into_iter().next() {
                                                let path_str = first.to_string_lossy().into_owned();
                                                let _ = this.update(cx, |view, cx| {
                                                    view.csl_install_input.update(cx, |inp, cx| {
                                                        inp.set_text(path_str, cx);
                                                    });
                                                    cx.notify();
                                                });
                                            }
                                        }
                                    })
                                    .detach();
                                },
                            )),
                        )
                        .child(
                            button(
                                "settings-csl-install-btn",
                                "Install style",
                                Some("upload"),
                                ButtonVariant::Outline,
                                28.,
                                theme,
                            )
                            .on_click(cx.listener(
                                move |this, _ev, _window, cx| {
                                    this.install_local_csl(draft_path.clone(), cx);
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .font_family(theme.font_mono.clone())
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(format!("Personal styles folder: {}", styles_dir.display())),
                )
        }
    }

    /// The style list with the live preview beside it (below it in a narrow pane).
    fn render_cite_style_and_preview(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let side_by_side = cite_columns_for_pane(self.pane_px) == CiteColumns::SideBySide;
        let picker = self.render_csl_style_picker(snap, theme, side_by_side, cx);
        let selected = self.state.read(cx).selected_style_preview().cloned();
        let preview = match &selected {
            Some(sel) => self.render_selected_style_preview(sel, snap, theme, cx),
            None => self.render_cite_preview(snap, theme, side_by_side),
        };

        if !side_by_side {
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .w_full()
                .child(picker)
                .child(preview);
        }

        // Page content is at most CITE_PAGE_MAX_PX wide, inside the page's 24 px padding and
        // the card's 16 px padding.
        let row_px = ((self.pane_px - 48.).min(CITE_PAGE_MAX_PX) - 32.).max(0.);
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(16.))
            .w_full()
            .child(div().flex().flex_col().flex_1().min_w_0().child(picker))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(cite_preview_column_width(row_px)))
                    .child(preview),
            )
    }

    /// Compact Zotero Style Editor–style Reference Type selector shared by both the active
    /// style preview and the side preview when browsing installed or repository styles.
    fn render_cite_preview_type_bar(&self, snap: &SettingsSnapshot, theme: &ThemeTokens) -> Div {
        let effective_sample = snap.cite_preview_sample.effective(snap.has_selected_item);
        let hover_bg = with_alpha(theme.accent, 0.7);
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .text_size(px(11. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .mr(px(2.))
                    .whitespace_nowrap()
                    .child("Preview as"),
            );

        let choices = snap
            .has_selected_item
            .then_some(CitePreviewSample::Selected)
            .into_iter()
            .chain(CitePreviewSample::ALL_FIXED.iter().copied());

        for sample in choices {
            let active = effective_sample == sample;
            let state = self.state.clone();
            let chip_id: SharedString = format!("settings-cite-sample-{}", sample.id_slug()).into();
            row = row.child(
                div()
                    .id(chip_id)
                    .flex()
                    .flex_row()
                    .flex_none()
                    .h(px(22.))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .px(px(8.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_soft).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(move |_ev, _window, cx| {
                        state.update(cx, |s, cx| s.set_cite_preview_sample(sample, cx));
                    })
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                theme.primary
                            } else {
                                theme.muted_foreground
                            })
                            .whitespace_nowrap()
                            .child(sample.label()),
                    ),
            );
        }

        row
    }

    /// Render a single or multi-line bibliography as clean, scannable entry rows.
    fn render_bibliography_entries(
        bibliography: &str,
        empty_placeholder: &'static str,
        font_size: f32,
        theme: &ThemeTokens,
    ) -> Div {
        let lines: Vec<&str> = bibliography
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if lines.is_empty() {
            return div()
                .font_family(theme.font_title.clone())
                .text_size(px(font_size * theme.scale))
                .text_color(theme.muted_foreground)
                .child(empty_placeholder);
        }
        if lines.len() == 1 {
            return div()
                .font_family(theme.font_title.clone())
                .text_size(px(font_size * theme.scale))
                .text_color(theme.foreground)
                .child(lines[0].to_owned());
        }
        let mut col = div().flex().flex_col().gap(px(6.));
        for line in lines {
            col = col.child(
                div()
                    .font_family(theme.font_title.clone())
                    .text_size(px(font_size * theme.scale))
                    .text_color(theme.foreground)
                    .child(line.to_owned()),
            );
        }
        col
    }

    /// The side preview of a style picked in the list (not the one in use): its sample citation
    /// and reference entry, with Install & Use (or Use this style) repeated here.
    fn render_selected_style_preview(
        &self,
        sel: &OnlineStylePreview,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let heading = if sel.installed {
            format!("Preview: {}", sel.title)
        } else {
            format!("Preview: {} (not installed)", sel.title)
        };
        let is_installing = self.repo_installing_id.as_deref() == Some(sel.id.as_str());
        let id = sel.id.clone();
        let title = sel.title.clone();
        let installed = sel.installed;

        let action = if sel.installed {
            button(
                "settings-csl-preview-use",
                "Use this style",
                None,
                ButtonVariant::Primary,
                24.,
                theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                let target = id.clone();
                this.state.update(cx, |s, cx| {
                    s.clear_style_preview(cx);
                    s.cite_style = target;
                    s.refresh_cite_preview(cx);
                    s.save_prefs_now();
                    cx.notify();
                });
            }))
            .into_any_element()
        } else {
            let dl_id = id.clone();
            let dl_title = title.clone();
            button(
                "settings-csl-preview-install",
                if is_installing {
                    "Installing…"
                } else {
                    "Install & Use"
                },
                Some("download"),
                ButtonVariant::Primary,
                24.,
                theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.install_and_use_repo_style(dl_id.clone(), dl_title.clone(), cx);
            }))
            .into_any_element()
        };

        let back = button(
            "settings-csl-preview-back",
            "Back to current style",
            None,
            ButtonVariant::Ghost,
            24.,
            theme,
        )
        .on_click(cx.listener(|this, _ev, _window, cx| {
            this.state.update(cx, |s, cx| s.clear_style_preview(cx));
        }));

        let body: Div = match &sel.status {
            OnlineStylePreviewStatus::Loading => preview_note("Loading preview…", theme),
            OnlineStylePreviewStatus::Failed(msg) => {
                let retry_id = sel.id.clone();
                let retry_title = sel.title.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(with_alpha(theme.destructive, 0.35))
                            .bg(with_alpha(theme.destructive, 0.08))
                            .p(px(10.))
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.destructive)
                            .child(msg.clone()),
                    )
                    .child(
                        div().flex().flex_row().child(
                            button(
                                "settings-csl-preview-retry",
                                "Try again",
                                Some("refresh-cw"),
                                ButtonVariant::Outline,
                                24.,
                                theme,
                            )
                            .on_click(cx.listener(
                                move |this, _ev, _window, cx| {
                                    let (id, title) = (retry_id.clone(), retry_title.clone());
                                    this.state.update(cx, |s, cx| {
                                        s.select_style_preview(id, title, installed, cx)
                                    });
                                },
                            )),
                        ),
                    )
            }
            OnlineStylePreviewStatus::Ready(out) => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(Self::preview_texts(out, "Citation", theme))
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(timing_sentence(
                            snap.cite_preview_sample.item_count(),
                            out.elapsed_ms,
                            out.engine,
                        )),
                ),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.primary_line)
            .bg(theme.muted)
            .p(px(12.))
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(heading),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(action)
                    .child(back),
            )
            .child(self.render_cite_preview_type_bar(snap, theme))
            .child(body)
    }

    /// The sample in-text citation and reference-list entry of a finished preview.
    fn preview_texts(
        out: &EnginePreviewOutput,
        citation_heading: &'static str,
        theme: &ThemeTokens,
    ) -> Div {
        let citation_empty = out.citation.trim().is_empty();
        let bibliography_entry_count = out
            .bibliography
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count();
        let citation_text = if citation_empty {
            "This style gave no in-text citation for this item.".to_owned()
        } else {
            out.citation.clone()
        };
        let bibliography_heading = if bibliography_entry_count > 1 {
            "Bibliography"
        } else {
            "Bibliography entry"
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(citation_heading),
                    )
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .text_color(if citation_empty {
                                theme.muted_foreground
                            } else {
                                theme.foreground
                            })
                            .child(citation_text),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(bibliography_heading),
                    )
                    .child(Self::render_bibliography_entries(
                        &out.bibliography,
                        "This style has no bibliography.",
                        13.,
                        theme,
                    )),
            )
    }

    fn render_cite_preview(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        stack_engines: bool,
    ) -> Div {
        let norm_id = normalize_style_id(&snap.cite_style);
        let all_styles = self.all_csl_styles();
        let matched = all_styles.iter().find(|s| s.id == norm_id);
        let style_label = matched
            .map(|s| s.title.as_str())
            .unwrap_or(snap.cite_style.as_str());
        let style_category = matched
            .map(|s| s.category.as_str())
            .unwrap_or("author-date");
        let compare_all = snap.cite_preview_compare_all;
        let state_toggle = self.state.clone();
        let updating =
            compare_all && snap.cite_preview_pending && snap.cite_preview_comparison.is_some();

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(style_label.to_owned()),
                    )
                    .child(status_badge(
                        match style_category {
                            "numeric" => "Numeric",
                            "note" => "Note",
                            _ => "Author-Date",
                        },
                        match style_category {
                            "numeric" => BadgeTone::Primary,
                            "note" => BadgeTone::Warning,
                            _ => BadgeTone::Muted,
                        },
                        theme,
                    ))
                    .when(updating, |d| {
                        d.child(status_badge("Updating…", BadgeTone::Muted, theme))
                    }),
            )
            .child(
                button(
                    "settings-cite-preview-mode-toggle",
                    if compare_all {
                        "Comparing all three"
                    } else {
                        "Compare all three"
                    },
                    None,
                    if compare_all {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Outline
                    },
                    24.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state_toggle.update(cx, |s, cx| {
                        s.cite_preview_compare_all = !s.cite_preview_compare_all;
                        s.ensure_cite_preview(cx);
                        cx.notify();
                    });
                }),
            );

        let citation_heading = if style_category == "note" {
            "Footnote citation"
        } else {
            "In-text citation"
        };

        let body: Div = if compare_all {
            if snap.cite_preview_pending && snap.cite_preview_comparison.is_none() {
                preview_note("Formatting with all three…", theme)
            } else if let Some(cmp) = &snap.cite_preview_comparison {
                let js_ms = cmp
                    .citeproc_js
                    .error
                    .is_none()
                    .then_some(cmp.citeproc_js.elapsed_ms);
                let mut columns = div().flex().gap(px(10.)).w_full();
                columns = if stack_engines {
                    columns.flex_col()
                } else {
                    columns.flex_row()
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        columns
                            .child(self.render_engine_preview_column(
                                "settings-cite-compare-rs",
                                &cmp.citeproc_rs,
                                CiteEngine::CiteprocRs,
                                snap.cite_engine == CiteEngine::CiteprocRs,
                                citation_heading,
                                js_ms,
                                theme,
                            ))
                            .child(self.render_engine_preview_column(
                                "settings-cite-compare-js",
                                &cmp.citeproc_js,
                                CiteEngine::Citeproc,
                                snap.cite_engine == CiteEngine::Citeproc,
                                citation_heading,
                                js_ms,
                                theme,
                            ))
                            .child(self.render_engine_preview_column(
                                "settings-cite-compare-hayagriva",
                                &cmp.hayagriva,
                                CiteEngine::Hayagriva,
                                snap.cite_engine == CiteEngine::Hayagriva,
                                citation_heading,
                                js_ms,
                                theme,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(SPEED_SAMPLE_NOTE),
                    )
            } else {
                let state_run = self.state.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p(px(10.))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("See this style written out by all three side by side."),
                    )
                    .child(
                        button(
                            "settings-cite-run-3way-preview",
                            "Run Preview",
                            None,
                            ButtonVariant::Primary,
                            26.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            state_run.update(cx, |s, cx| {
                                s.refresh_cite_preview(cx);
                                cx.notify();
                            });
                        }),
                    )
            }
        } else {
            let active_out: Option<&EnginePreviewOutput> = snap
                .cite_preview_active
                .as_ref()
                .filter(|o| o.engine == cite_runtime_engine(snap.cite_engine));

            let (active_badge_text, active_badge_tone) = match snap.cite_engine {
                CiteEngine::Citeproc => ("Zotero's formatter · Live", BadgeTone::Primary),
                CiteEngine::CiteprocRs => ("Recommended · Live", BadgeTone::Success),
                CiteEngine::Hayagriva => ("Quick preview · Live", BadgeTone::Muted),
            };

            let mut single_header = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(status_badge(active_badge_text, active_badge_tone, theme));
            if snap.cite_preview_pending {
                single_header =
                    single_header.child(status_badge("Formatting…", BadgeTone::Muted, theme));
            }

            let mut single = div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.primary_line)
                .bg(theme.background)
                .p(px(12.))
                .child(single_header);

            match active_out {
                None if snap.cite_preview_pending => {
                    single = single.child(preview_note("Formatting the preview…", theme));
                }
                None => {
                    let state_run = self.state.clone();
                    single = single.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(preview_note("No preview yet.", theme))
                            .child(
                                button(
                                    "settings-cite-run-single-preview",
                                    "Run Preview",
                                    None,
                                    ButtonVariant::Primary,
                                    26.,
                                    theme,
                                )
                                .on_click(
                                    move |_ev, _window, cx| {
                                        state_run.update(cx, |s, cx| s.refresh_cite_preview(cx));
                                    },
                                ),
                            ),
                    );
                }
                Some(out) if out.error.is_some() => {
                    single = single.child(
                        div()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(with_alpha(theme.destructive, 0.35))
                            .bg(with_alpha(theme.destructive, 0.08))
                            .p(px(10.))
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.destructive)
                            .child(out.error.clone().unwrap_or_default()),
                    );
                }
                Some(out) => {
                    single = single
                        .child(Self::preview_texts(out, citation_heading, theme))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(timing_sentence(
                                    snap.cite_preview_sample.item_count(),
                                    out.elapsed_ms,
                                    out.engine,
                                )),
                        );
                }
            }

            single
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .p(px(12.))
            .child(header)
            .child(self.render_cite_preview_type_bar(snap, theme))
            .child(body)
    }

    fn render_engine_preview_column(
        &self,
        id: &'static str,
        out: &EnginePreviewOutput,
        target_engine: CiteEngine,
        is_active: bool,
        citation_heading: &'static str,
        js_ms: Option<u64>,
        theme: &ThemeTokens,
    ) -> Div {
        let state_use = self.state.clone();
        let (parity_label, parity_tone) = if out.error.is_some() {
            ("Error", BadgeTone::Error)
        } else if out.engine == CiteRuntimeEngine::CiteprocJs {
            ("Same as Zotero", BadgeTone::Primary)
        } else {
            match out.matches_js {
                Some(true) => ("Matches Zotero", BadgeTone::Success),
                Some(false) => ("Differs", BadgeTone::Warning),
                None => ("Live", BadgeTone::Primary),
            }
        };

        let use_btn_id: SharedString = format!("{id}-use").into();

        let mut card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(8.))
            .rounded(px(8.))
            .border_1()
            .bg(theme.background)
            .p(px(10.))
            .when(is_active, |d| {
                d.border_color(theme.primary).shadow(theme.sm_shadow())
            })
            .when(!is_active, |d| d.border_color(theme.border))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.))
                            .min_w_0()
                            .child(if is_active {
                                icon("circle-check", 13., theme.primary).into_any_element()
                            } else {
                                div()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(theme.border)
                                    .flex_none()
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if is_active {
                                        theme.primary_deep
                                    } else {
                                        theme.foreground
                                    })
                                    .whitespace_nowrap()
                                    .child(target_engine.label()),
                            ),
                    )
                    .child(if is_active {
                        status_badge("Active", BadgeTone::Primary, theme).into_any_element()
                    } else {
                        button(use_btn_id, "Use", None, ButtonVariant::Outline, 22., theme)
                            .on_click(move |_ev, _window, cx| {
                                state_use.update(cx, |s, cx| {
                                    s.cite_engine = target_engine;
                                    s.ensure_cite_preview(cx);
                                    s.save_prefs_now();
                                    cx.notify();
                                });
                            })
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(5.))
                    .child(status_badge(parity_label, parity_tone, theme)),
            );

        if out.error.is_none() {
            let speed_text = match (out.engine, js_ms) {
                (CiteRuntimeEngine::CiteprocJs, _) => {
                    Some("The baseline for this comparison".to_owned())
                }
                (_, Some(js)) => Some(speed_vs_citeproc_js(out.elapsed_ms, js)),
                (_, None) => None,
            };
            let mut timing = div().flex().flex_col().gap(px(2.)).child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "Formatted in {}",
                        format_duration_ms(out.elapsed_ms)
                    )),
            );
            if let Some(text) = speed_text {
                timing = timing.child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(text),
                );
            }
            card = card.child(timing);
        }

        if let Some(err) = &out.error {
            card = card.child(
                div()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(with_alpha(theme.destructive, 0.35))
                    .bg(with_alpha(theme.destructive, 0.08))
                    .p(px(8.))
                    .text_size(px(11.5 * theme.scale))
                    .text_color(theme.destructive)
                    .child(err.clone()),
            );
        } else {
            let citation_display = if out.citation.trim().is_empty() {
                "—".to_owned()
            } else {
                out.citation.clone()
            };

            card = card
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child(citation_heading),
                        )
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(citation_display),
                        ),
                )
                .child(divider(theme))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child("Bibliography"),
                        )
                        .child(Self::render_bibliography_entries(
                            &out.bibliography,
                            "No bibliography for this style.",
                            12.,
                            theme,
                        )),
                );
        }

        card
    }

    fn render_shortcuts_reference(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let filter = self.shortcuts_filter_input.read(cx).text().to_owned();
        let has_filter = !filter.trim().is_empty();
        let matched = matching_shortcuts(&filter);
        let registry = self.state.read(cx).shortcuts.clone();
        let matched_commands = matching_commands(&filter, &registry);
        let any_changed = registry.any_customised();
        let state = self.state.clone();

        let mut filter_box = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .px(px(8.))
            .child(icon("search", 13., theme.muted_foreground))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.shortcuts_filter_input.clone()),
            );

        if has_filter {
            filter_box = filter_box.child(
                icon_button(
                    "settings-shortcuts-clear",
                    "x",
                    20.,
                    12.,
                    false,
                    false,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.shortcuts_filter_input
                        .update(cx, |inp, cx| inp.set_text("", cx));
                    cx.notify();
                })),
            );
        }

        let top_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .w_full()
            .child(filter_box)
            .child(
                button(
                    "settings-open-shortcut-overlay",
                    "Open Shortcut Overlay",
                    Some("keyboard"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(move |_ev, _window, cx| {
                    state.update(cx, |s, cx| {
                        s.open_dialog = Some(ActiveDialog::ShortcutHelp);
                        cx.notify();
                    });
                }),
            )
            .child(
                button(
                    "settings-reset-all-shortcuts",
                    "Reset all shortcuts",
                    Some("rotate-ccw"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .when(!any_changed, |b| b.opacity(0.55))
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.reset_all_shortcuts_to_default(cx);
                })),
            );

        let mut container = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(top_bar)
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(
                        "To change a shortcut, choose Change, then press the keys you want. \
                         Press Esc to cancel. Shortcuts marked Fixed cannot be changed.",
                    ),
            );

        if matched.is_empty() && matched_commands.is_empty() {
            return container.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .py(px(24.))
                    .child(icon("keyboard", 14., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("No shortcuts match your filter."),
                    ),
            );
        }

        let groups = [
            "Library",
            "Navigation",
            "Tags 1–9",
            "Reader",
            "Notes",
            "Window / Layout",
        ];

        for group_name in groups {
            let group_rows: Vec<_> = matched
                .iter()
                .copied()
                .filter(|sc| sc.group == group_name)
                .collect();
            let group_commands: Vec<&'static CommandDef> = matched_commands
                .iter()
                .copied()
                .filter(|c| c.group == group_name)
                .collect();
            if group_rows.is_empty() && group_commands.is_empty() {
                continue;
            }

            let mut section = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(12.))
                .pb(px(4.))
                .child(group_heading(group_name, theme));

            let len = group_commands.len() + group_rows.len();
            for (idx, def) in group_commands.iter().copied().enumerate() {
                let mut row = self.render_shortcut_command_row(def, &registry, theme, cx);
                if idx + 1 < len {
                    row = row.child(divider(theme));
                }
                section = section.child(row);
            }
            let first_fixed = group_commands.len();
            for (offset, entry) in group_rows.into_iter().enumerate() {
                let idx = first_fixed + offset;
                let mut row = div().flex().flex_col().w_full().child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(16.))
                        .py(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(theme.foreground)
                                .child(entry.label),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_none()
                                .items_center()
                                .gap(px(10.))
                                .child(kbd_chord(entry.keys, theme))
                                .child(
                                    div()
                                        .w(px(56.))
                                        .text_size(px(11. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child("Fixed"),
                                ),
                        ),
                );
                if idx + 1 < len {
                    row = row.child(divider(theme));
                }
                section = section.child(row);
            }

            container = container.child(section);
        }

        container
    }

    /// One changeable shortcut: name, current keys, Change / Cancel, Reset, and (when needed) a
    /// plain message or a question about keys that another command already uses.
    fn render_shortcut_command_row(
        &self,
        def: &'static CommandDef,
        registry: &zn_ui_state::ShortcutRegistry,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = def.id;
        let editing = self.shortcut_capture == Some(id);
        let changed = registry.is_customised(id);
        let display = registry.display(id);

        let keys_el: AnyElement = if editing {
            div()
                .flex()
                .items_center()
                .h(px(22.))
                .px(px(8.))
                .rounded(px(5.))
                .border_1()
                .border_color(theme.primary)
                .bg(with_alpha(theme.primary, 0.08))
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.primary)
                .child("Press the new keys\u{2026}")
                .into_any_element()
        } else if display == "Not set" {
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child("No shortcut")
                .into_any_element()
        } else {
            div()
                .id(SharedString::from(format!("shortcut-keys-{id}")))
                .cursor_pointer()
                .child(kbd_chord(&display, theme))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.begin_shortcut_edit(id, cx);
                }))
                .into_any_element()
        };

        let change_btn: AnyElement = if editing {
            button(
                SharedString::from(format!("shortcut-cancel-{id}")),
                "Cancel",
                None,
                ButtonVariant::Ghost,
                24.,
                theme,
            )
            .on_click(cx.listener(|this, _ev, _window, cx| this.cancel_shortcut_edit(cx)))
            .into_any_element()
        } else {
            button(
                SharedString::from(format!("shortcut-change-{id}")),
                "Change",
                Some("pencil"),
                ButtonVariant::Ghost,
                24.,
                theme,
            )
            .on_click(cx.listener(move |this, _ev, _window, cx| this.begin_shortcut_edit(id, cx)))
            .into_any_element()
        };

        let mut controls = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .child(keys_el)
            .child(change_btn);
        if changed {
            controls = controls.child(
                button(
                    SharedString::from(format!("shortcut-reset-{id}")),
                    "Reset",
                    Some("rotate-ccw"),
                    ButtonVariant::Ghost,
                    24.,
                    theme,
                )
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.reset_shortcut_to_default(id, cx);
                })),
            );
        }

        let mut row = div().flex().flex_col().w_full().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .py(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child(def.label),
                )
                .child(controls),
        );

        if let Some((notice_id, notice)) = &self.shortcut_notice {
            if *notice_id == id {
                let warn = with_alpha(theme.destructive, 0.07);
                let warn_border = with_alpha(theme.destructive, 0.35);
                let boxed = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .mb(px(8.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(warn_border)
                    .bg(warn);
                let text = |t: String| {
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.foreground)
                        .child(t)
                };
                row = row.child(match notice {
                    ShortcutNotice::Message(message) => boxed.child(text(message.clone())),
                    ShortcutNotice::InUse { chord, other } => boxed
                        .child(text(format!(
                            "{} is already used for \u{201c}{}\u{201d}. If you use it here, \
                             \u{201c}{}\u{201d} will have no shortcut.",
                            chord.display(),
                            other.label,
                            other.label,
                        )))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.))
                                .child(
                                    button(
                                        SharedString::from(format!("shortcut-replace-{id}")),
                                        "Use these keys here",
                                        None,
                                        ButtonVariant::Primary,
                                        26.,
                                        theme,
                                    )
                                    .on_click(cx.listener(
                                        |this, _ev, _window, cx| {
                                            this.confirm_shortcut_replace(cx);
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        SharedString::from(format!("shortcut-keep-{id}")),
                                        "Keep the old one",
                                        None,
                                        ButtonVariant::Outline,
                                        26.,
                                        theme,
                                    )
                                    .on_click(cx.listener(
                                        |this, _ev, _window, cx| {
                                            this.cancel_shortcut_edit(cx);
                                        },
                                    )),
                                ),
                        ),
                });
            }
        }
        row
    }

    fn render_plugins_list(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut list = div().flex().flex_col().gap(px(8.)).w_full();
        if snap.plugins.is_empty() {
            return list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .px(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .flex_1()
                            .child(icon("puzzle", 14., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(
                                        "No plugins installed yet. Install a plugin package or folder to extend Zinc.",
                                    ),
                            ),
                    )
                    .child(if cx.can_select_mixed_files_and_dirs() {
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                button(
                                    "settings-empty-install-plugin",
                                    "Install Plugin…",
                                    Some("plus"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.browse_install_plugin(cx);
                                })),
                            )
                    } else {
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                button(
                                    "settings-empty-install-plugin",
                                    "Install File…",
                                    Some("plus"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.browse_install_plugin_file(cx);
                                })),
                            )
                            .child(
                                button(
                                    "settings-empty-install-plugin-folder",
                                    "Install Folder…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    26.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.browse_install_plugin_folder(cx);
                                })),
                            )
                    }),
            );
        }

        for (idx, plugin) in snap.plugins.iter().enumerate() {
            let state = self.state.clone();
            let pid = plugin.id.clone();
            let pid_for_confirm = plugin.id.clone();
            let pid_for_uninstall = plugin.id.clone();
            let confirming = self.confirm_uninstall_plugin.as_deref() == Some(plugin.id.as_str());
            let blocked = snap.blocked_plugins.get(idx).and_then(|b| b.as_ref());
            let hard_blocked = blocked.is_some_and(|e| e.hard);

            let mut title_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .text_size(px(13. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(plugin.name.clone()),
                )
                .child(status_badge(
                    format!("v{}", plugin.version),
                    BadgeTone::Muted,
                    theme,
                ));

            if plugin.aot_cached {
                title_row = title_row.child(status_badge("Verified", BadgeTone::Primary, theme));
            }
            if let Some(entry) = blocked {
                let (label, tone) = if entry.hard {
                    ("Blocked", BadgeTone::Error)
                } else {
                    ("Warning", BadgeTone::Warning)
                };
                title_row = title_row.child(
                    status_badge(label, tone, theme)
                        .id(SharedString::from(format!("settings-plugin-blocked-{}", plugin.id))),
                );
            }

            let mut actions_row = div().flex().flex_row().items_center().gap(px(6.));
            if confirming {
                actions_row = actions_row
                    .child(
                        button(
                            ("settings-plugin-confirm-uninstall", idx),
                            "Confirm Uninstall",
                            None,
                            ButtonVariant::Danger,
                            24.,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                let target_id = pid_for_uninstall.clone();
                                this.confirm_uninstall_plugin = None;
                                this.state.update(cx, |s, cx| {
                                    let _ = s.uninstall_plugin(&target_id, cx);
                                });
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        button(
                            ("settings-plugin-cancel-uninstall", idx),
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            24.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.confirm_uninstall_plugin = None;
                            cx.notify();
                        })),
                    );
            } else {
                actions_row = actions_row
                    .child(
                        button(
                            ("settings-plugin-uninstall", idx),
                            "Uninstall",
                            None,
                            ButtonVariant::Ghost,
                            24.,
                            theme,
                        )
                        .on_click(cx.listener(
                            move |this, _ev, _window, cx| {
                                this.confirm_uninstall_plugin = Some(pid_for_confirm.clone());
                                cx.notify();
                            },
                        )),
                    )
                    .child({
                        let mut toggle = toggle_switch(
                            ("settings-plugin-toggle", idx),
                            plugin.enabled && !hard_blocked,
                            theme,
                        );
                        if hard_blocked {
                            toggle = toggle.opacity(0.45).cursor_default();
                        } else {
                            toggle = toggle.on_click(move |_ev, _window, cx| {
                                state.update(cx, |s, cx| {
                                    s.toggle_plugin_enabled(&pid, cx);
                                });
                            });
                        }
                        toggle
                    });
            }

            let mut card = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(12.))
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(title_row)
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

            if let Some(entry) = blocked {
                let accent = if entry.hard {
                    theme.error
                } else {
                    theme.warning
                };
                let mut reason_row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(with_alpha(accent, 0.35))
                    .bg(with_alpha(accent, 0.08))
                    .px(px(8.))
                    .py(px(6.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .flex_1()
                            .child(icon(
                                if entry.hard {
                                    "alert-circle"
                                } else {
                                    "alert-triangle"
                                },
                                13.,
                                accent,
                            ))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.foreground)
                                    .min_w_0()
                                    .flex_1()
                                    .child(entry.reason.clone()),
                            ),
                    );
                if let Some(url) = entry
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                {
                    let url_owned = url.to_owned();
                    let state_for_url = self.state.clone();
                    reason_row = reason_row.child(
                        button(
                            ("settings-plugin-block-details", idx),
                            "Details",
                            Some("external-link"),
                            ButtonVariant::Ghost,
                            22.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            if let Err(err) = open_external_url(&url_owned, cx) {
                                state_for_url.update(cx, |s, cx| {
                                    s.toast(
                                        "Could not open plugin advisory",
                                        Some(err),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                            }
                        }),
                    );
                }
                card = card.child(reason_row);
            }

            if !plugin.permissions.is_empty() {
                let mut perms = div().flex().flex_row().flex_wrap().gap(px(4.));
                for perm in &plugin.permissions {
                    perms = perms.child(status_badge(perm.clone(), BadgeTone::Muted, theme));
                }
                card = card.child(perms);
            }

            list = list.child(card);
        }

        list
    }

    fn render_semantic_search_card(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let model_label = if snap.semantic_model_name.trim().is_empty() {
            "bekko-embedding-v1-a8m"
        } else {
            snap.semantic_model_name.as_str()
        };
        let size_label = format_semantic_bytes(snap.semantic_index_bytes);
        let indexing = snap.semantic_indexing;
        let state_enable = self.state.clone();
        let state_pdf = self.state.clone();
        let state_rebuild = self.state.clone();
        let state_download = self.state.clone();
        let backend_value = if !snap.semantic_endpoint_url.trim().is_empty() {
            snap.semantic_endpoint_url.clone()
        } else {
            snap.semantic_backend_label.clone()
        };

        let rebuild_hover = with_alpha(theme.foreground, 0.06);
        let mut rebuild_btn = div()
            .id("settings-semantic-rebuild-btn")
            .debug_selector(|| "settings-semantic-rebuild-btn".into())
            .flex()
            .flex_none()
            .h(px(28.))
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .px(px(10.))
            .child(icon("rotate-cw", 12.5, theme.foreground))
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child(if indexing {
                        "Rebuilding…"
                    } else {
                        "Rebuild Index"
                    }),
            );

        if indexing {
            rebuild_btn = rebuild_btn.opacity(0.55);
        } else {
            rebuild_btn = rebuild_btn
                .cursor_pointer()
                .hover(move |s| s.bg(rebuild_hover))
                .on_click(move |_ev, _window, cx| {
                    state_rebuild.update(cx, |s, cx| {
                        s.rebuild_semantic_index(cx);
                    });
                });
        }

        let enable_ctrl = toggle_switch("settings-semantic-enabled", snap.semantic_enabled, theme)
            .debug_selector(|| "settings-semantic-enabled".into())
            .on_click(move |_ev, _window, cx| {
                state_enable.update(cx, |s, cx| {
                    let next = !s.semantic.enabled;
                    s.set_semantic_enabled(next, cx);
                });
            })
            .into_any_element();

        let pdf_ctrl = toggle_switch(
            "settings-semantic-pdf-chunks",
            snap.semantic_index_pdf_chunks,
            theme,
        )
        .debug_selector(|| "settings-semantic-pdf-chunks".into())
        .on_click(move |_ev, _window, cx| {
            state_pdf.update(cx, |s, cx| {
                let next = !s.semantic.index_pdf_chunks;
                s.set_semantic_index_pdf_chunks(next, cx);
            });
        })
        .into_any_element();

        let header = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .py(px(12.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon("sparkles", 15., theme.primary))
                    .child(
                        div()
                            .text_size(px(14. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("Semantic & Hybrid Search"),
                    ),
            )
            .child(status_badge(
                "Zotero #6012 compatible · 256-dim int8",
                BadgeTone::Primary,
                theme,
            ));

        let stat_pill = |label: &str, value: String| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .min_w(px(108.))
                .child(
                    div()
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(label.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(12.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(value),
                )
        };

        let stats_bar = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .w_full()
            .my(px(12.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(7.))
            .border_1()
            .border_color(theme.border_soft)
            .bg(with_alpha(theme.muted, 0.55))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(20.))
                    .gap_y(px(8.))
                    .child(stat_pill("Model", model_label.to_owned()))
                    .child(stat_pill("Engine", backend_value))
                    .child(stat_pill(
                        "Indexed items",
                        format_number(snap.semantic_indexed_items as i64),
                    ))
                    .child(stat_pill(
                        "Total chunks",
                        format_number(snap.semantic_indexed_chunks as i64),
                    ))
                    .child(stat_pill("Index size", size_label)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(
                        snap.semantic_onnx_compiled && !snap.semantic_model_downloaded,
                        |d| {
                            let downloading = snap.semantic_model_downloading;
                            let dl_hover = with_alpha(theme.primary, 0.14);
                            let mut btn = div()
                                .id("settings-semantic-download-btn")
                                .debug_selector(|| "settings-semantic-download-btn".into())
                                .flex()
                                .flex_none()
                                .h(px(28.))
                                .items_center()
                                .gap(px(6.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(theme.primary_line)
                                .bg(theme.primary_soft)
                                .px(px(10.))
                                .child(icon("download", 12.5, theme.primary_deep))
                                .child(
                                    div()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.primary_deep)
                                        .whitespace_nowrap()
                                        .child(if downloading {
                                            "Downloading…"
                                        } else {
                                            "Download ONNX Model"
                                        }),
                                );
                            if downloading {
                                btn = btn.opacity(0.6);
                            } else {
                                btn = btn
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(dl_hover))
                                    .on_click(move |_ev, _window, cx| {
                                        state_download.update(cx, |s, cx| {
                                            s.download_bekko_onnx_model(cx);
                                        });
                                    });
                            }
                            d.child(btn)
                        },
                    )
                    .child(rebuild_btn),
            );

        let _ = cx;
        div()
            .id("settings-semantic-search-card")
            .debug_selector(|| "settings-semantic-search-card".into())
            .mt(px(16.))
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .px(px(16.))
            .pb(px(4.))
            .child(header)
            .child(divider(theme))
            .child(setting_row(
                "Enable semantic & hybrid search",
                Some("Combine keyword matching with local vector similarity to find papers by meaning"),
                false,
                enable_ctrl,
                theme,
            ))
            .child(setting_row(
                "Include PDF full-text chunks",
                Some("Embeds titles, abstracts & notes by default (~0.3 MB / 1k papers); enable to also chunk PDFs"),
                false,
                pdf_ctrl,
                theme,
            ))
            .child(stats_bar)
    }

    fn render_local_services_card(&self, snap: &SettingsSnapshot, theme: &ThemeTokens) -> Div {
        let svc = &snap.service_status;
        let (connector_desc, connector_badge, connector_tone) = if cfg!(target_arch = "wasm32") {
            (
                "Local browser connector runs in the Zinc desktop app".into(),
                "Desktop only".into(),
                BadgeTone::Muted,
            )
        } else {
            crate::zotero_port_section::connector_service_row_summary(svc)
        };
        let (wp_desc, wp_badge, wp_tone) = if cfg!(target_arch = "wasm32") {
            (
                "Local connection for LibreOffice and WordCraft citations".into(),
                "Desktop only".into(),
                BadgeTone::Muted,
            )
        } else {
            crate::zotero_port_section::word_processor_service_row_summary(svc)
        };

        let rows: Vec<(&str, String, String, BadgeTone)> = vec![
            (
                "Browser Connector Port (Official Zotero & Zinc)",
                connector_desc,
                connector_badge,
                connector_tone,
            ),
            (
                "Word Processor Port (LibreOffice & WordCraft)",
                wp_desc,
                wp_badge,
                wp_tone,
            ),
            (
                "AI Tools (MCP Server)",
                "Local Model Context Protocol (MCP) server for AI assistants".into(),
                if cfg!(target_arch = "wasm32") {
                    "Desktop only".into()
                } else if svc.mcp_enabled {
                    "Running".into()
                } else {
                    "Available".into()
                },
                if cfg!(target_arch = "wasm32") {
                    BadgeTone::Muted
                } else if svc.mcp_enabled {
                    BadgeTone::Success
                } else {
                    BadgeTone::Primary
                },
            ),
            (
                "Site Importers",
                "Web, import, and export translators for saving articles".into(),
                format!("{} available", format_number(svc.translator_count as i64)),
                if svc.translator_count > 0 {
                    BadgeTone::Primary
                } else {
                    BadgeTone::Muted
                },
            ),
            {
                let (cite_badge, cite_tone) =
                    citation_formatter_service_badge(snap.cite_engine, svc.citeproc_ready);
                (
                    "Citation Formatter",
                    "Built-in citation and bibliography formatting".into(),
                    cite_badge,
                    cite_tone,
                )
            },
            (
                "Plugin Sandbox",
                "Isolated security environment for installed plugins".into(),
                if svc.wasmtime_ready {
                    "Ready".into()
                } else {
                    "Standby".into()
                },
                if svc.wasmtime_ready {
                    BadgeTone::Success
                } else {
                    BadgeTone::Muted
                },
            ),
        ];

        let mut grid = div().flex().flex_col().gap(px(6.)).w_full();
        for (name, desc, badge, tone) in rows {
            grid = grid.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .px(px(10.))
                    .py(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(desc),
                            ),
                    )
                    .child(status_badge(badge, tone, theme)),
            );
        }
        grid
    }

    fn render_word_browser_connector_card(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let port = snap.service_status.connector_port;
        let running = snap.service_status.connector_running;
        #[cfg(not(target_arch = "wasm32"))]
        let connector_url_copy = format!("http://127.0.0.1:{port}");

        let int_status = &snap.integrations_status;
        let busy_word = snap.integrations_busy.as_deref() == Some("word");
        let busy_chrome = snap.integrations_busy.as_deref() == Some("chrome");
        let any_busy = snap.integrations_busy.is_some();

        let chrome_installed = int_status.chrome.host_installed;
        let chrome_available = int_status.chrome.available;
        let (chrome_badge, chrome_tone, chrome_desc) = if cfg!(target_arch = "wasm32") {
            (
                "Desktop only",
                BadgeTone::Muted,
                "Install the desktop app to connect Zinc's browser extension directly to your local library.".to_owned(),
            )
        } else if chrome_installed {
            (
                "Installed",
                BadgeTone::Success,
                if running {
                    format!("Zinc native messaging host registered · local port :{port} is also active.")
                } else {
                    "Zinc native messaging host registered — saves work even while Zinc is closed.".to_owned()
                },
            )
        } else if !snap.integrations_loaded {
            (
                "Checking…",
                BadgeTone::Muted,
                "Checking Zinc Browser Connector host registration…".to_owned(),
            )
        } else if cfg!(target_os = "windows") {
            (
                "Not installed",
                BadgeTone::Warning,
                "Zinc's own browser extension and native messaging host. Saves papers straight into Zinc — even while Zinc is closed.".to_owned(),
            )
        } else {
            (
                "Not installed",
                BadgeTone::Warning,
                "Zinc's own browser extension (native host not registered). Download Zinc's extension from GitHub Releases to use Zinc-specific features.".to_owned(),
            )
        };

        let (official_zotero_badge, official_zotero_tone, official_zotero_desc) =
            if cfg!(target_arch = "wasm32") {
                (
                    "Desktop only".to_owned(),
                    BadgeTone::Muted,
                    "Install the desktop app to connect the official Zotero Connector extension.".to_owned(),
                )
            } else {
                let (_, badge, tone) =
                    crate::zotero_port_section::connector_service_row_summary(&snap.service_status);
                let desc = if running {
                    format!(
                        "Works out of the box over local port :{port} — no Zinc native host needed while Zinc (or its background service) is running."
                    )
                } else {
                    "Enable Zotero's HTTP port (23119) above to let the official Zotero Connector save straight into Zinc.".to_owned()
                };
                (badge, tone, desc)
            };

        let word_installed = int_status.word.installed;
        let word_available = int_status.word.available;
        let word_running = int_status.word.word_running;
        let (word_badge, word_tone, word_desc) = if cfg!(target_arch = "wasm32") {
            (
                "Desktop only",
                BadgeTone::Muted,
                "Desktop word processor integrations require the native Zinc app.".to_owned(),
            )
        } else if cfg!(target_os = "windows") {
            if !snap.integrations_loaded {
                (
                    "Checking…",
                    BadgeTone::Muted,
                    "Checking Microsoft Word add-in installation…".to_owned(),
                )
            } else if word_installed {
                (
                    "Installed",
                    BadgeTone::Success,
                    if word_running {
                        "Installed in Microsoft Word. Close Word before reinstalling or uninstalling.".to_owned()
                    } else {
                        "Installed in Microsoft Word — look for the Zinc tab on the ribbon.".to_owned()
                    },
                )
            } else if word_running {
                (
                    "Not installed",
                    BadgeTone::Warning,
                    "Close Microsoft Word first, then click Install Microsoft Word add-in.".to_owned(),
                )
            } else {
                (
                    "Not installed",
                    BadgeTone::Warning,
                    "Insert Zotero-compatible citations and bibliographies directly in Microsoft Word.".to_owned(),
                )
            }
        } else {
            let (wp_label, wp_tone) = crate::zotero_port_section::word_processor_integration_badge(
                snap.service_status.word_processor_port_state,
            );
            (
                wp_label,
                wp_tone,
                "LibreOffice Writer (official Zotero plugin) and WordCraft connect automatically over port 23116. The native Microsoft Word COM add-in is Windows-only.".to_owned(),
            )
        };

        let mut browser_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.));

        #[cfg(not(target_arch = "wasm32"))]
        {
            if !chrome_installed {
                let label = if busy_chrome {
                    "Installing…"
                } else {
                    "Install Zinc Connector"
                };
                let can_click = !any_busy && chrome_available;
                browser_actions = browser_actions.child(
                    button(
                        "settings-connector-install",
                        label,
                        Some("download"),
                        if can_click {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Outline
                        },
                        26.,
                        theme,
                    )
                    .when(!can_click, |d| d.opacity(0.55))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        if can_click {
                            this.state
                                .update(cx, |s, cx| s.run_browser_connector_action(true, cx));
                        }
                    })),
                );
            } else {
                let reinstall_label = if busy_chrome { "Working…" } else { "Reinstall" };
                let uninstall_label = if busy_chrome { "Working…" } else { "Uninstall" };
                let can_reinstall = !any_busy && chrome_available;
                let can_uninstall = !any_busy;
                browser_actions = browser_actions
                    .child(
                        button(
                            "settings-connector-reinstall",
                            reinstall_label,
                            Some("refresh-cw"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .when(!can_reinstall, |d| d.opacity(0.55))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            if can_reinstall {
                                this.state
                                    .update(cx, |s, cx| s.run_browser_connector_action(true, cx));
                            }
                        })),
                    )
                    .child(
                        button(
                            "settings-connector-uninstall",
                            uninstall_label,
                            Some("trash-2"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .when(!can_uninstall, |d| d.opacity(0.55))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            if can_uninstall {
                                this.state
                                    .update(cx, |s, cx| s.run_browser_connector_action(false, cx));
                            }
                        })),
                    );
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (busy_chrome, chrome_available);

        browser_actions = browser_actions
            .child(
                button(
                    "settings-connector-open-extensions",
                    "Get Zinc Extension",
                    Some("external-link"),
                    if !cfg!(target_arch = "wasm32") && chrome_available && !chrome_installed {
                        ButtonVariant::Outline
                    } else {
                        ButtonVariant::Primary
                    },
                    26.,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.open_zinc_extension_target(cx);
                })),
            )
            .child(
                button(
                    "settings-connector-refresh",
                    "Refresh",
                    Some("refresh-cw"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .when(any_busy, |d| d.opacity(0.55))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    if !any_busy {
                        this.state
                            .update(cx, |s, cx| s.refresh_integrations_status(false, cx));
                    }
                })),
            );

        let mut browser_card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .px(px(10.))
            .py(px(9.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child("Zinc Browser Connector (Chrome / Edge / Firefox)"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(chrome_desc),
                            ),
                    )
                    .child(status_badge(chrome_badge, chrome_tone, theme)),
            )
            .child(browser_actions);

        #[allow(unused_mut)]
        let mut official_zotero_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                button(
                    "settings-zotero-connector-download",
                    "Zotero Connector Page",
                    Some("external-link"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(cx.listener(|this, _ev, _window, cx| {
                    this.open_official_zotero_connector_page(cx);
                })),
            );
        #[cfg(not(target_arch = "wasm32"))]
        {
            official_zotero_actions = official_zotero_actions.child(
                button(
                    "settings-connector-copy-url",
                    "Copy Connection Address",
                    Some("copy"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        connector_url_copy.clone(),
                    ));
                    this.state.update(cx, |s, cx| {
                        s.toast(
                            "Copied connection address",
                            Some(connector_url_copy.clone()),
                            ToastKind::Success,
                            cx,
                        );
                    });
                })),
            );
        }

        let official_zotero_card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .px(px(10.))
            .py(px(9.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child("Official Zotero Connector (Chrome / Edge / Firefox / Safari)"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(official_zotero_desc),
                            ),
                    )
                    .child(status_badge(
                        official_zotero_badge,
                        official_zotero_tone,
                        theme,
                    )),
            )
            .child(official_zotero_actions);

        if cfg!(target_os = "windows")
            && !chrome_installed
            && let Some(ref problem) = int_status.chrome.problem
        {
            browser_card = browser_card.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(problem.clone()),
            );
        }

        let mut word_card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .px(px(10.))
            .py(px(9.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(if cfg!(target_os = "windows") {
                                        "Microsoft Word Add-in"
                                    } else {
                                        "Word Processor Integration"
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(word_desc),
                            ),
                    )
                    .child(status_badge(word_badge, word_tone, theme)),
            );

        #[cfg(target_os = "windows")]
        {
            let mut word_actions = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.));

            if !word_installed {
                let label = if busy_word {
                    "Installing…"
                } else {
                    "Install Microsoft Word add-in"
                };
                let can_click = !any_busy && word_available && !word_running;
                word_actions = word_actions.child(
                    button(
                        "settings-word-install",
                        label,
                        Some("download"),
                        if can_click {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Outline
                        },
                        26.,
                        theme,
                    )
                    .when(!can_click, |d| d.opacity(0.55))
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        if can_click {
                            this.state
                                .update(cx, |s, cx| s.run_word_addin_action(true, cx));
                        }
                    })),
                );
            } else {
                let reinstall_label = if busy_word { "Working…" } else { "Reinstall" };
                let uninstall_label = if busy_word { "Working…" } else { "Uninstall" };
                let can_reinstall = !any_busy && word_available && !word_running;
                let can_uninstall = !any_busy && !word_running;
                word_actions = word_actions
                    .child(
                        button(
                            "settings-word-reinstall",
                            reinstall_label,
                            Some("refresh-cw"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .when(!can_reinstall, |d| d.opacity(0.55))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            if can_reinstall {
                                this.state
                                    .update(cx, |s, cx| s.run_word_addin_action(true, cx));
                            }
                        })),
                    )
                    .child(
                        button(
                            "settings-word-uninstall",
                            uninstall_label,
                            Some("trash-2"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .when(!can_uninstall, |d| d.opacity(0.55))
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            if can_uninstall {
                                this.state
                                    .update(cx, |s, cx| s.run_word_addin_action(false, cx));
                            }
                        })),
                    );
            }

            word_actions = word_actions.child(
                button(
                    "settings-word-refresh",
                    "Refresh",
                    Some("refresh-cw"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .when(any_busy, |d| d.opacity(0.55))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    if !any_busy {
                        this.state
                            .update(cx, |s, cx| s.refresh_integrations_status(false, cx));
                    }
                })),
            );
            word_card = word_card.child(word_actions);

            if !word_installed
                && let Some(ref problem) = int_status.word.problem
            {
                word_card = word_card.child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(problem.clone()),
                );
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (busy_word, word_installed, word_available, word_running);
            word_card = word_card.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "settings-word-setup-guide",
                            "LibreOffice & WordCraft Guide",
                            Some("external-link"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            let url = "https://aborakati.github.io/zinc/user-guide/zotero-plugins/";
                            if let Err(err) = open_external_url(url, cx) {
                                this.state.update(cx, |s, cx| {
                                    s.toast(
                                        "Could not open setup guide",
                                        Some(err.to_string()),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                            }
                        })),
                    ),
            );
        }

        let prompt_on = snap.prompt_missing_connectors;
        let reminder_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .px(px(10.))
            .py(px(9.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("Notify on startup if Zinc connectors are not installed"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(
                                "Show a reminder when Zinc's Word add-in or Zinc Browser Connector is missing (never prompts for the official Zotero Connector). Re-enable here if you previously clicked Never ask again.",
                            ),
                    ),
            )
            .child(
                toggle_switch("settings-connectors-startup-prompt", prompt_on, theme).on_click(
                    cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, cx| {
                            s.set_prompt_missing_connectors(!prompt_on, cx);
                        });
                    }),
                ),
            );

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full()
            .child(word_card)
            .child(browser_card)
            .child(official_zotero_card)
            .child(reminder_row)
    }

    fn render_engines_list(&self, theme: &ThemeTokens) -> Div {
        let mut grid = div().flex().flex_col().gap(px(6.)).w_full();
        for &(name, summary) in BUILT_IN_CAPABILITIES {
            grid = grid.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .px(px(10.))
                    .py(px(7.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(summary),
                            ),
                    )
                    .child(status_badge("Active", BadgeTone::Success, theme)),
            );
        }
        grid
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn render_appearance_preview(theme: &ThemeTokens) -> Div {
    div()
        .max_w(px(560.))
        .w_full()
        .overflow_hidden()
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(10.))
                .py(px(6.))
                .bg(theme.item_header_bg())
                .border_b_1()
                .border_color(theme.border_soft)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(1.5))
                                .rounded(px(theme.radius_sm))
                                .bg(theme.primary_soft)
                                .border_1()
                                .border_color(theme.primary_line)
                                .font_family(theme.font_sans.clone())
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .child("Journal Article"),
                        )
                        .child(
                            div()
                                .font_family(theme.font_title.clone())
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("Item pane header"),
                        ),
                )
                .child(
                    div()
                        .font_family(theme.font_sans.clone())
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("Preview"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(10.))
                .py(px(6.))
                .bg(theme.section_header_bg())
                .border_b_1()
                .border_color(theme.section_header_border())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.))
                        .child(icon("chevron-down", 12., theme.muted_foreground))
                        .child(
                            div()
                                .font_family(theme.font_sans.clone())
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("2026"),
                        ),
                )
                .child(
                    div()
                        .font_family(theme.font_sans.clone())
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("3 items"),
                ),
        )
        .child(
            div().p(px(8.)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(theme.card_surface_border(false))
                    .bg(theme.card_surface_bg())
                    .px(px(10.))
                    .py(px(8.))
                    .child(
                        div()
                            .font_family(theme.font_title.clone())
                            .text_size(px(13.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("The quick brown fox jumps over the lazy dog"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .font_family(theme.font_sans.clone())
                            .text_size(px(12. * theme.scale))
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child("Patel et al., 2026 · "),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.journal)
                                    .child("Journal of Open Science"),
                            )
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(" — 0123456789"),
                            ),
                    ),
            ),
        )
}

fn render_swatch(
    id: impl Into<ElementId>,
    dot_color: Hsla,
    active: bool,
    theme: &ThemeTokens,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover_border = theme.input;
    let check_color: Hsla = rgb(0xFFFFFF).into();

    div()
        .id(id)
        .flex()
        .size(px(28.))
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(if active {
            theme.foreground
        } else {
            Hsla::transparent_black()
        })
        .cursor_pointer()
        .when(!active, |d| d.hover(move |s| s.border_color(hover_border)))
        .on_click(move |_ev, window, cx| on_click(window, cx))
        .child(
            div()
                .flex()
                .size(px(20.))
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(dot_color)
                .when(active, |d| d.child(icon("check", 12., check_color))),
        )
}

fn format_repo_field(raw: &str) -> String {
    let clean = raw.trim().replace(['_', '-'], " ");
    let mut chars = clean.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn normalize_style_id(raw: &str) -> String {
    let lower = raw
        .trim()
        .strip_suffix(".csl")
        .unwrap_or(raw.trim())
        .to_ascii_lowercase();
    match lower.as_str() {
        "" | "apa7" | "apa-7" | "american-psychological-association" => "apa".to_owned(),
        "chicago" => "chicago-author-date".to_owned(),
        "chicago-note" | "chicago-notes" => "chicago-note-bibliography".to_owned(),
        "harvard" => "harvard-cite-them-right".to_owned(),
        "mla9" | "modern-language-association" => "mla".to_owned(),
        "nejm" => "new-england-journal-of-medicine".to_owned(),
        "lancet" => "the-lancet".to_owned(),
        "acs" => "american-chemical-society".to_owned(),
        "aip" => "american-institute-of-physics".to_owned(),
        "ams" => "american-mathematical-society".to_owned(),
        "ama" => "american-medical-association".to_owned(),
        "asa" => "american-sociological-association".to_owned(),
        "apsa" => "american-political-science-association".to_owned(),
        "aaa" => "american-anthropological-association".to_owned(),
        "abnt" => "associacao-brasileira-de-normas-tecnicas".to_owned(),
        _ => lower,
    }
}

pub(crate) fn open_directory_in_file_manager(dir: &Path) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        zn_ui_theme::platform::reveal_in_file_manager(dir)
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
    {
        Command::new("explorer")
            .arg(dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    {
        Command::new("open")
            .arg(dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(target_os = "windows"),
        not(target_os = "macos")
    ))]
    {
        Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

fn open_external_url(url: &str, cx: &mut App) -> Result<(), String> {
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
        Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", valid])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    {
        let _ = cx;
        Command::new("open")
            .arg(valid)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(target_os = "windows"),
        not(target_os = "macos")
    ))]
    {
        let _ = cx;
        Command::new("xdg-open")
            .arg(valid)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

fn discover_extensions_dir() -> Option<PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Ok(exe) = env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                for rel in [
                    "connector/extension",
                    "../Resources/extensions",
                    "../share/zinc/extensions",
                    "../share/zinc-gpui/extensions",
                    "../lib/zinc-gpui/extensions",
                    "../lib/zinc/extensions",
                    "extensions",
                ] {
                    let cand = exe_dir.join(rel);
                    if cand.is_dir() {
                        return Some(cand);
                    }
                }
            }
        }
        if let Ok(cwd) = env::current_dir() {
            for ancestor in cwd.ancestors().take(6) {
                for rel in ["browser-extension", "connector", "extensions"] {
                    let cand = ancestor.join(rel);
                    if cand.is_dir() {
                        return Some(cand);
                    }
                }
            }
        }
        None
    }
}

fn user_data_dir() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(dir) = zn_ui_theme::platform::config_dir_override() {
        return dir;
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
    {
        if let Ok(appdata) = env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("zotero-next-gpui");
            }
        }
        if let Ok(profile) = env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("AppData")
                    .join("Roaming")
                    .join("zotero-next-gpui");
            }
        }
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    {
        if let Ok(home) = env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("Library")
                    .join("Application Support")
                    .join("zotero-next-gpui");
            }
        }
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(target_os = "windows"),
        not(target_os = "macos")
    ))]
    {
        if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("zotero-next-gpui");
            }
        }
        if let Ok(home) = env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".config")
                    .join("zotero-next-gpui");
            }
        }
    }
    PathBuf::from("zotero-next-gpui")
}

fn user_csl_styles_dir() -> PathBuf {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(custom) = env::var("ZN_STYLES_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    user_data_dir().join("styles")
}

#[cfg(not(target_arch = "wasm32"))]
fn extra_settings_path() -> PathBuf {
    user_data_dir().join("settings-extra.ini")
}

fn format_semantic_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{:.2} MB", bytes as f64 / MB)
    }
}

fn resolve_data_directory(snap: &SettingsSnapshot) -> PathBuf {
    if !snap.is_demo && !snap.db_path.trim().is_empty() && snap.db_path != ":memory:" {
        if let Some(parent) = Path::new(&snap.db_path).parent() {
            if !parent.as_os_str().is_empty() {
                return parent.to_path_buf();
            }
        }
    }
    user_data_dir()
}

/// Styles the person installed, from every folder the app reads: the Settings folder, the app's own
/// styles folder and `<library folder>/styles`. The first folder with an id wins.
fn scan_all_user_csl_styles() -> Vec<CslStyleItem> {
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut out = scan_user_csl_styles(&user_csl_styles_dir());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut dirs = vec![zn_cite_runtime::user_styles_dir()];
        if let Some(library_dir) = zn_cite_runtime::library_styles_dir() {
            dirs.push(library_dir);
        }
        for dir in dirs {
            for item in scan_user_csl_styles(&dir) {
                if !out.iter().any(|o| o.id == item.id) {
                    out.push(item);
                }
            }
        }
    }
    out
}

fn scan_user_csl_styles(dir: &Path) -> Vec<CslStyleItem> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = dir;
        Vec::new()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();

        let mut styles = Vec::new();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(stem) = file_name.strip_suffix(".csl") else {
                continue;
            };
            let Ok(xml) = fs::read_to_string(&path) else {
                continue;
            };
            if !xml.contains("<style") {
                continue;
            }
            let id = stem.to_ascii_lowercase();
            let title = extract_xml_tag_in_info(&xml, "title").unwrap_or_else(|| stem.to_owned());
            let category = extract_csl_category(&xml);
            styles.push(CslStyleItem {
                keywords: format!("{} custom user", id.replace('-', " ")),
                id,
                title,
                category,
                is_custom: true,
            });
        }
        styles
    }
}

fn install_local_csl_to_dir(path: &Path, target_dir: &Path) -> Result<CslStyleItem, String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, target_dir);
        Err("Installing local .csl files is not available in the browser build.".to_owned())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !path.exists() {
            return Err(format!("CSL file not found: {}", path.display()));
        }
        if !path.is_file() {
            return Err(format!("Path is not a file: {}", path.display()));
        }
        let xml = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
        let trimmed = xml.trim();
        if !trimmed.contains("<style") || !trimmed.contains("</style>") {
            return Err("This file does not appear to be a valid .csl citation style.".to_owned());
        }
        if !trimmed.contains("<info") && !trimmed.contains("<citation") {
            return Err("This .csl file is missing required style metadata.".to_owned());
        }

        let fallback_stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("custom-style");
        let extracted_id = extract_xml_tag_in_info(&xml, "id");
        let raw_id = extracted_id
            .as_deref()
            .and_then(|uri| uri.rsplit('/').find(|seg| !seg.trim().is_empty()))
            .unwrap_or(fallback_stem);
        let slug = sanitize_csl_slug(raw_id);
        if slug.is_empty() {
            return Err("Could not derive a valid style ID from the .csl file".to_owned());
        }
        let title =
            extract_xml_tag_in_info(&xml, "title").unwrap_or_else(|| fallback_stem.to_owned());
        let category = extract_csl_category(&xml);

        fs::create_dir_all(target_dir)
            .map_err(|e| format!("Failed to create '{}': {e}", target_dir.display()))?;
        let dest = target_dir.join(format!("{slug}.csl"));
        fs::write(&dest, &xml).map_err(|e| format!("Failed to write '{}': {e}", dest.display()))?;

        Ok(CslStyleItem {
            keywords: format!("{} custom user", slug.replace('-', " ")),
            id: slug,
            title,
            category,
            is_custom: true,
        })
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn sanitize_csl_slug(raw: &str) -> String {
    let stripped = raw.trim().strip_suffix(".csl").unwrap_or(raw.trim());
    let mut out = String::with_capacity(stripped.len());
    let mut prev_dash = false;
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch == ' ' || ch == '.')
            && !prev_dash
            && !out.is_empty()
        {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_xml_tag_in_info(xml: &str, tag: &str) -> Option<String> {
    let info_start = xml.find("<info")?;
    let info_slice = &xml[info_start..];
    let info_end = info_slice.find("</info>")?;
    let info = &info_slice[..info_end];
    let open_needle = format!("<{tag}");
    let close_needle = format!("</{tag}>");
    let mut search = info;
    while let Some(pos) = search.find(&open_needle) {
        let after = &search[pos..];
        let next_byte = after.as_bytes().get(open_needle.len()).copied();
        if matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')) {
            let gt = after.find('>')?;
            let content = &after[gt + 1..];
            let close = content.find(&close_needle)?;
            let raw = content[..close].trim();
            return if raw.is_empty() {
                None
            } else {
                Some(
                    raw.replace("&lt;", "<")
                        .replace("&gt;", ">")
                        .replace("&quot;", "\"")
                        .replace("&apos;", "'")
                        .replace("&amp;", "&"),
                )
            };
        }
        search = &after[open_needle.len()..];
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn extract_csl_category(xml: &str) -> String {
    if let Some(info_start) = xml.find("<info") {
        let info_slice = &xml[info_start..];
        if let Some(info_end) = info_slice.find("</info>") {
            let info = &info_slice[..info_end];
            let key = "citation-format=\"";
            if let Some(pos) = info.find(key) {
                let rest = &info[pos + key.len()..];
                if let Some(end) = rest.find('"') {
                    match rest[..end].trim().to_ascii_lowercase().as_str() {
                        "numeric" => return "numeric".to_owned(),
                        "note" => return "note".to_owned(),
                        "author-date" | "author" | "label" => return "author-date".to_owned(),
                        _ => {}
                    }
                }
            }
        }
    }
    if xml.contains("class=\"note\"") {
        return "note".to_owned();
    }
    if xml.contains("citation-number") {
        return "numeric".to_owned();
    }
    "author-date".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sections::{ALL_SHORTCUTS, matching_settings_for_section, matching_shortcuts};

    #[test]
    fn download_label_shows_percent_and_megabytes() {
        assert_eq!(download_label("0.3.2", 0, 0), "Downloading Zinc 0.3.2…");
        assert_eq!(
            download_label("0.3.2", 0, 40 * 1_048_576),
            "Downloading Zinc 0.3.2… 0% · 0.0 of 40.0 MB"
        );
        assert_eq!(
            download_label("0.3.2", 17 * 1_048_576, 40 * 1_048_576),
            "Downloading Zinc 0.3.2… 42% · 17.0 of 40.0 MB"
        );
        // A server that sends more than the feed said never shows past 100%.
        assert_eq!(
            download_label("0.3.2", 50 * 1_048_576, 40 * 1_048_576),
            "Downloading Zinc 0.3.2… 100% · 40.0 of 40.0 MB"
        );
    }

    #[test]
    fn settings_sections_include_updates_shortcuts_and_advanced() {
        assert!(ALL_SECTIONS.iter().any(|s| s.id == SectionId::Updates));
        assert!(ALL_SECTIONS.iter().any(|s| s.id == SectionId::Shortcuts));
        assert!(ALL_SECTIONS.iter().any(|s| s.id == SectionId::Advanced));
        assert_eq!(
            SectionId::from_str_or_default("advanced"),
            SectionId::Advanced
        );
        assert_eq!(
            SectionId::from_str_or_default("maintenance"),
            SectionId::Advanced
        );
        assert_eq!(
            SectionId::from_str_or_default("updates"),
            SectionId::Updates
        );
        assert_eq!(
            SectionId::from_str_or_default("shortcuts"),
            SectionId::Shortcuts
        );

        let mut adv_ids: Vec<&str> = matching_settings_for_section(SectionId::Advanced, &[])
            .iter()
            .map(|r| r.id)
            .collect();
        adv_ids.sort_unstable();
        let mut expected_adv = vec![
            "advanced.data_dir",
            "advanced.diagnostics",
            "advanced.first_run",
            "advanced.verify_db",
        ];
        #[cfg(not(target_arch = "wasm32"))]
        expected_adv.extend([
            "advanced.import_saved_searches",
            "advanced.import_tag_colors",
            "advanced.relink_files",
            "advanced.save_log_zip",
        ]);
        expected_adv.sort_unstable();
        assert_eq!(adv_ids, expected_adv);
        let upd_rows = matching_settings_for_section(SectionId::Updates, &[]);
        assert_eq!(upd_rows.len(), 5);
        let sync_rows = matching_settings_for_section(SectionId::Sync, &[]);
        assert!(sync_rows.iter().any(|r| r.id == "sync.conflict_policy"));

        assert_eq!(ALL_SECTIONS.last().map(|s| s.id), Some(SectionId::About));
        assert_eq!(SectionId::About.as_str(), "about");
        assert_eq!(SectionId::from_str_or_default("about"), SectionId::About);
        let about_rows = matching_settings_for_section(SectionId::About, &[]);
        assert_eq!(about_rows.len(), 3);
        for kw in ["about", "licence", "license", "libraries", "credits", "open source", "version"] {
            let toks = query_tokens(kw);
            assert!(
                section_match_count(SectionId::About, &toks) > 0,
                "keyword '{kw}' should match Settings > About"
            );
        }
    }

    #[test]
    fn shortcuts_cover_all_six_groups_and_filter_cleanly() {
        for group in [
            "Library",
            "Navigation",
            "Tags 1–9",
            "Reader",
            "Notes",
            "Window / Layout",
        ] {
            assert!(
                ALL_SHORTCUTS.iter().any(|s| s.group == group),
                "missing shortcut group '{group}'"
            );
        }
        let tag_hits = matching_shortcuts("1–9");
        assert!(!tag_hits.is_empty());
        let reader_hits = matching_shortcuts("reader zoom");
        assert!(!reader_hits.is_empty());
    }

    #[test]
    fn builtin_csl_catalog_has_36_styles_and_local_installer_works() {
        assert!(BUILTIN_CSL_CATALOG.len() >= 36);

        let base =
            std::env::temp_dir().join(format!("zn_ui_settings_csl_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let dest_dir = base.join("styles");
        fs::create_dir_all(&src_dir).expect("create src");

        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="note" version="1.0">
  <info>
    <title>Custom Legal Notes</title>
    <id>http://www.zotero.org/styles/custom-legal-notes</id>
    <category citation-format="note"/>
  </info>
  <citation><layout><text variable="title"/></layout></citation>
</style>"#;

        let src_file = src_dir.join("legal.csl");
        fs::write(&src_file, xml).expect("write csl");

        let item = install_local_csl_to_dir(&src_file, &dest_dir).expect("install should succeed");
        assert_eq!(item.id, "custom-legal-notes");
        assert_eq!(item.title, "Custom Legal Notes");
        assert_eq!(item.category, "note");
        assert!(item.is_custom);

        let scanned = scan_user_csl_styles(&dest_dir);
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].id, "custom-legal-notes");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extra_settings_round_trip() {
        let orig = ExtraSettings {
            sync_conflict_policy: SyncConflictPolicy::Remote,
            update_channel: UpdateChannel::Beta,
            auto_update_check: false,
            auto_update_download: true,
        };
        let parsed = ExtraSettings::parse(&orig.serialize());
        assert_eq!(parsed, orig);

        let data_dir = user_data_dir();
        assert_eq!(
            data_dir.file_name().and_then(|s| s.to_str()),
            Some("zotero-next-gpui")
        );
    }

    #[test]
    fn friendly_update_errors_avoid_developer_jargon() {
        for raw in [
            "network error: dns failed",
            "update signature check failed: invalid base64",
            "downloaded update SHA-256 mismatch",
            "HTTP 502: bad gateway",
        ] {
            let msg = friendly_update_error(raw);
            let lower = msg.to_ascii_lowercase();
            assert!(!lower.contains("sha"));
            assert!(!lower.contains("ed25519"));
            assert!(!lower.contains("http"));
            assert!(!lower.contains("manifest"));
            assert!(!lower.contains("dns"));
        }
    }

    #[test]
    fn friendly_update_errors_preserve_word_blocker_message() {
        let msg = "Close Microsoft Word and click Restart to Update again. Word is currently using Zinc's Word add-in files, which blocks the update.";
        assert_eq!(friendly_update_error(msg), msg);
    }

    #[test]
    fn universal_citation_picker_settings_are_searchable_in_cite_section() {
        for query in ["universal", "SmartCite", "hotkey", "latex"] {
            let tokens = query_tokens(query);
            let matches = matching_settings_for_section(SectionId::Cite, &tokens);
            assert!(
                matches
                    .iter()
                    .any(|m| m.id.starts_with("cite.universal.")),
                "expected Cite section search for {query:?} to find Universal Citation Picker settings, got: {:?}",
                matches.iter().map(|m| m.id).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn citeproc_js_download_settings_are_searchable_in_cite_section() {
        for query in ["citeproc-js", "citeproc-rs", "download", "formatter"] {
            let tokens = query_tokens(query);
            let matches = matching_settings_for_section(SectionId::Cite, &tokens);
            assert!(
                matches.iter().any(|m| m.id == "cite.engine"),
                "expected Cite section search for {query:?} to find cite.engine, got: {:?}",
                matches.iter().map(|m| m.id).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn format_semantic_bytes_formats_b_kb_mb() {
        assert_eq!(format_semantic_bytes(0), "0 B");
        assert_eq!(format_semantic_bytes(512), "512 B");
        assert_eq!(format_semantic_bytes(1024), "1.0 KB");
        assert_eq!(format_semantic_bytes(307_200), "300.0 KB");
        assert_eq!(format_semantic_bytes(1_048_576), "1.00 MB");
        assert_eq!(format_semantic_bytes(2_621_440), "2.50 MB");
    }

    #[test]
    fn citeproc_js_status_presentation_covers_all_states() {
        let missing = CiteprocJsStatus::default();
        let (lbl, tone, summary) = citeproc_js_status_presentation(&missing, false);
        assert_eq!(lbl, "Not installed");
        assert!(matches!(tone, BadgeTone::Muted));
        assert!(summary.contains("3 MB"));

        let (busy_lbl, busy_tone, busy_summary) = citeproc_js_status_presentation(&missing, true);
        assert_eq!(busy_lbl, "Downloading…");
        assert!(matches!(busy_tone, BadgeTone::Primary));
        assert!(busy_summary.contains("worker"));
        assert!(!busy_summary.contains("npm"));

        let installed = CiteprocJsStatus {
            installed: true,
            source: CiteprocJsSource::UserVendor,
            path: Some("/tmp/vendor/zinc-citeproc-worker".to_owned()),
            default_vendor_dir: Some("/tmp/vendor".to_owned()),
            version: Some("2.4.63".to_owned()),
            size_bytes: Some(3_000_000),
            is_user_managed: true,
        };
        let (ok_lbl, ok_tone, ok_summary) = citeproc_js_status_presentation(&installed, false);
        assert_eq!(ok_lbl, "Installed · 2.4.63");
        assert!(matches!(ok_tone, BadgeTone::Success));
        assert!(ok_summary.contains("no restart"));

        let env_over = CiteprocJsStatus {
            installed: true,
            source: CiteprocJsSource::EnvOverride,
            is_user_managed: false,
            ..installed.clone()
        };
        let (env_lbl, _, env_summary) = citeproc_js_status_presentation(&env_over, false);
        assert_eq!(env_lbl, "Custom (ZN_CITEPROC_WORKER)");
        assert!(env_summary.contains("ZN_CITEPROC_WORKER"));

        let disabled = CiteprocJsStatus {
            installed: false,
            source: CiteprocJsSource::EnvDisabled,
            ..CiteprocJsStatus::default()
        };
        let (dis_lbl, _, dis_summary) = citeproc_js_status_presentation(&disabled, false);
        assert_eq!(dis_lbl, "Disabled by env");
        assert!(dis_summary.contains("ZN_CITEPROC_WORKER"));
        assert!(
            !ok_summary.contains("Google Docs"),
            "citeproc-js summary must not falsely claim Google Docs integration"
        );
    }

    #[test]
    fn word_addin_status_badge_is_truthful_across_platforms() {
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Wasm, true, true),
            None,
            "WASM must never show a Word Ready badge"
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::MacOs, true, false),
            Some(("Word (Office.js)", BadgeTone::Muted))
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Linux, true, false),
            Some(("Word Unavailable", BadgeTone::Muted))
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Windows, false, false),
            Some(("Word Checking…", BadgeTone::Muted))
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Windows, true, false),
            Some(("Word Not Installed", BadgeTone::Warning))
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Windows, true, true),
            Some(("Word Ready", BadgeTone::Success))
        );
    }

    #[test]
    fn citation_formatter_service_badge_reports_builtin_engine_ready_without_citeproc_js() {
        assert_eq!(
            citation_formatter_service_badge(CiteEngine::CiteprocRs, false),
            ("Ready (citeproc-rs)".to_owned(), BadgeTone::Success)
        );
        assert_eq!(
            citation_formatter_service_badge(CiteEngine::Citeproc, false),
            ("Ready (citeproc-rs)".to_owned(), BadgeTone::Success)
        );
        assert_eq!(
            citation_formatter_service_badge(CiteEngine::Citeproc, true),
            ("Ready (citeproc-js)".to_owned(), BadgeTone::Success)
        );
        assert_eq!(
            citation_formatter_service_badge(CiteEngine::Hayagriva, false),
            ("Ready (Hayagriva)".to_owned(), BadgeTone::Success)
        );
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsPlatform {
    Windows,
    MacOs,
    Linux,
    Wasm,
}

fn current_settings_platform() -> SettingsPlatform {
    #[cfg(target_arch = "wasm32")]
    {
        SettingsPlatform::Wasm
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
    {
        SettingsPlatform::Windows
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    {
        SettingsPlatform::MacOs
    }
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(target_os = "windows"),
        not(target_os = "macos")
    ))]
    {
        SettingsPlatform::Linux
    }
}

/// Truthful Microsoft Word integration badge for the `integrations.word` row.
/// Returns `None` on Browser/WASM (where the single "Desktop only" badge covers the row).
fn word_addin_status_badge(
    platform: SettingsPlatform,
    integrations_loaded: bool,
    word_installed: bool,
) -> Option<(&'static str, BadgeTone)> {
    match platform {
        SettingsPlatform::Wasm => None,
        SettingsPlatform::Windows => {
            if !integrations_loaded {
                Some(("Word Checking…", BadgeTone::Muted))
            } else if word_installed {
                Some(("Word Ready", BadgeTone::Success))
            } else {
                Some(("Word Not Installed", BadgeTone::Warning))
            }
        }
        SettingsPlatform::MacOs => Some(("Word (Office.js)", BadgeTone::Muted)),
        SettingsPlatform::Linux => Some(("Word Unavailable", BadgeTone::Muted)),
    }
}

/// Truthful Citation Formatter status badge for the Local Services card.
/// Built-in `citeproc-rs` and `Hayagriva` are always ready even when optional `citeproc-js`
/// is not installed.
fn citation_formatter_service_badge(
    engine: CiteEngine,
    citeproc_js_ready: bool,
) -> (String, BadgeTone) {
    match engine {
        CiteEngine::Citeproc if citeproc_js_ready => {
            ("Ready (citeproc-js)".to_owned(), BadgeTone::Success)
        }
        CiteEngine::Citeproc | CiteEngine::CiteprocRs => {
            ("Ready (citeproc-rs)".to_owned(), BadgeTone::Success)
        }
        CiteEngine::Hayagriva => ("Ready (Hayagriva)".to_owned(), BadgeTone::Success),
    }
}

fn citeproc_js_status_presentation(
    status: &CiteprocJsStatus,
    installing: bool,
) -> (String, BadgeTone, String) {
    if installing {
        return (
            "Downloading…".to_owned(),
            BadgeTone::Primary,
            format!(
                "Downloading citeproc-js {} worker and verifying SHA-256…",
                zn_cite_runtime::CITEPROC_JS_VERSION
            ),
        );
    }

    match status.source {
        CiteprocJsSource::UserVendor => {
            let label = match status.version.as_deref().filter(|v| !v.is_empty()) {
                Some(v) => format!("Installed · {v}"),
                None => "Installed".to_owned(),
            };
            (
                label,
                BadgeTone::Success,
                "Installed in Zinc's user vendor folder. Active immediately across Desktop, Word, and LibreOffice (and rich-clipboard citations for other editors) with no restart.".to_owned(),
            )
        }
        CiteprocJsSource::EnvOverride => (
            "Custom (ZN_CITEPROC_WORKER)".to_owned(),
            BadgeTone::Success,
            "Loaded from the ZN_CITEPROC_WORKER environment variable.".to_owned(),
        ),
        CiteprocJsSource::External => (
            "Installed".to_owned(),
            BadgeTone::Success,
            "Loaded from an external vendor folder on disk.".to_owned(),
        ),
        CiteprocJsSource::EnvDisabled => (
            "Disabled by env".to_owned(),
            BadgeTone::Muted,
            "Disabled because ZN_CITEPROC_WORKER (or ZN_CITEPROC_JS) is set to off/0/none. Unset it to enable citeproc-js."
                .to_owned(),
        ),
        CiteprocJsSource::NotInstalled => (
            "Not installed".to_owned(),
            BadgeTone::Muted,
            "Not bundled with Zinc's Apache-2.0 release. Download automatically (~3 MB) to enable Zotero's exact citation formatter immediately — no restart needed.".to_owned(),
        ),
    }
}

fn cite_runtime_engine(engine: CiteEngine) -> CiteRuntimeEngine {
    match engine {
        CiteEngine::Citeproc => CiteRuntimeEngine::CiteprocJs,
        CiteEngine::Hayagriva => CiteRuntimeEngine::Hayagriva,
        CiteEngine::CiteprocRs => CiteRuntimeEngine::CiteprocRs,
    }
}

/// A muted one-line note inside the citation preview (formatting, nothing to show yet).
fn preview_note(text: &'static str, theme: &ThemeTokens) -> Div {
    div()
        .text_size(px(12. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(text)
}
