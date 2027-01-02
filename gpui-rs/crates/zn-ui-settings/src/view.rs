#[cfg(not(target_arch = "wasm32"))]
use std::env;
#[cfg(not(target_arch = "wasm32"))]
use std::fs;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::process::Command;
use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, App, AppContext, AsyncApp, ClickTiming, Context, Div, ElementId, Entity,
    FontWeight, Hsla, InteractiveElement, IntoElement, Keystroke, MouseButton, ParentElement,
    PathPromptOptions, Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Subscription, WeakEntity, Window, anchored, deferred, div, px, relative, rgb,
};
use zn_cite_format::CiteRuntimeEngine;
use zn_cite_runtime::{
    CiteprocJsSource, CiteprocJsStatus, EnginePreviewOutput, RepoStyleEntry, ThreeEnginePreview,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_http_fetch::proxies::{ProxyConfig, ProxyRule};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, CardViewConfig, Chord,
    CiteEngine, CommandDef, GraphicsMode, GroupBy, InstalledPluginInfo, ItemPaneHeaderMode, MenuAction, PopupMenuItem, PreparePreviews,
    PendingUpdateNotificationAction, QuickSearchMode, ServiceStatus, StyleGroupBy, StyleSort,
    SyncState, ToastKind, UpdateNotificationPhase, ViewMode,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::{BaseDirInfo, StoragePatch, StorageView};
use zn_ui_theme::{
    BasePalette, ButtonVariant, CardSurfaceStyle, ColorSchemeId, ContrastLevel, CornerStyle,
    CustomThemeOverrides, ElasticScroll, FontChoice, ItemHeaderStyle, JournalColorStyle,
    LogicalStyled, ScrollEdges, SectionHeaderStyle, TextInputEvent, ThemeMode, ThemeTokens,
    TitleFontChoice, WhenExt, ZnTextInput, button, divider, elastic_viewport, focus_ring_shadows,
    format_number, hot_call, icon, icon_button, is_tab_key, parse_hex_color, scroll_thumb_overlay,
    tf, toggle_switch, tr, tr_args, tr_plural, v_divider, with_alpha,
};
use zn_i18n::{Arg, MsgId};

use crate::controls::{
    BadgeTone, filter_chip, group_heading, menu_chip, kbd_chord, segmented, setting_row, status_badge,
};
use crate::sections::{
    ALL_SECTIONS, SectionId, SettingMeta, localized_group_label, localized_section_description,
    localized_section_label, localized_setting_description, localized_setting_label,
    matching_commands,
    matching_settings_for_section, matching_shortcuts, query_tokens, section_match_count,
    section_meta, total_match_count,
};
use gpui::{FocusHandle, KeyDownEvent};
use zn_ui_state::{
    CiteColumns, CitePreviewSample, OnlineStylePreview, OnlineStylePreviewStatus,
    cite_columns_for_pane, cite_preview_column_width, format_duration_ms,
    settings_pane_width, speed_vs_citeproc_js, timing_sentence,
};

mod setting_row;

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

const TEXT_SIZE_OPTIONS: &[(u32, &'static str)] = &[
    (12, "12px"),
    (13, "13px"),
    (14, "14px"),
    (15, "15px"),
    (16, "16px"),
    (18, "18px"),
    (20, "20px"),
];

const TOUCHPAD_SCROLL_OPTIONS: &[(f32, &'static str)] = &[
    (1.0, "1"),
    (2.0, "2"),
    (3.0, "3"),
    (4.0, "4"),
    (6.0, "6"),
    (8.0, "8"),
    (12.0, "12"),
];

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

    fn label(self) -> SharedString {
        match self {
            Self::Stable => tr(MsgId::SettingsUpdateChannelStable),
            Self::Beta => tr(MsgId::SettingsUpdateChannelBeta),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UpdateUiState {
    Idle,
    Checking,
    UpToDate,
    Available(zn_updater::updater::UpdateManifest),
    /// `received` of `total` bytes so far; `total` is the size the signed feed declares.
    Downloading {
        manifest: zn_updater::updater::UpdateManifest,
        received: u64,
        total: u64,
    },
    Downloaded {
        version: String,
        path: PathBuf,
        manifest: zn_updater::updater::UpdateManifest,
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
    match zn_updater::updater::installed_version() {
        Some(stamp) => {
            let ver = zn_updater::updater::display_version(stamp);
            tr_args(MsgId::SettingsUpdateZincVersion, &[("version", ver.as_str())]).to_string()
        }
        None => tr(MsgId::SettingsUpdateZincDevBuild).to_string(),
    }
}

/// "Downloading Zinc 0.3.2… 42% · 17.0 of 40.0 MB": the Updates row while an update downloads.
fn download_label(version: &str, received: u64, total: u64) -> String {
    if total == 0 {
        return tr_args(MsgId::SettingsUpdateDownloadingVer, &[("version", version)]).to_string();
    }
    let received = received.min(total);
    let mb = |b: u64| b as f64 / 1_048_576.0;
    let pct_s = (received * 100 / total).to_string();
    let done_s = format!("{:.1}", mb(received));
    let total_s = format!("{:.1}", mb(total));
    tr_args(
        MsgId::SettingsUpdateDownloadingProgress,
        &[
            ("version", version),
            ("pct", pct_s.as_str()),
            ("done", done_s.as_str()),
            ("total", total_s.as_str()),
        ],
    )
    .to_string()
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
        tr(MsgId::SettingsUpdateErrConnect).to_string()
    } else if lower.contains("minimum") || lower.contains("manually") {
        tr(MsgId::SettingsUpdateErrManual).to_string()
    } else if lower.contains("signature")
        || lower.contains("sha")
        || lower.contains("hash")
        || lower.contains("mismatch")
        || lower.contains("insecure")
        || lower.contains("too large")
        || lower.contains("exceeded")
    {
        tr(MsgId::SettingsUpdateErrVerify).to_string()
    } else if lower.contains("development build") {
        tr(MsgId::SettingsUpdateErrPreview).to_string()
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
        tr(MsgId::SettingsUpdateErrGeneric).to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExtraSettings {
    update_channel: UpdateChannel,
    auto_update_check: bool,
    /// "Download automatically": fetch an available update as soon as a check finds one (off by default).
    auto_update_download: bool,
}

impl Default for ExtraSettings {
    fn default() -> Self {
        Self {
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
            "update_channel={}\nauto_update_check={}\nauto_update_download={}\n",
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
    fields: Vec<String>,
    /// Date of the last change to the style, in a form that sorts as text.
    updated: String,
}

impl CslStyleItem {
    fn category_label(&self) -> SharedString {
        match self.category.as_str() {
            "numeric" => tr(MsgId::IntStyleNumeric),
            "note" => tr(MsgId::ListChildNote),
            _ => tr(MsgId::IntStyleAuthorDate),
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

fn localized_repo_format_label(format: &str) -> SharedString {
    match format {
        "numeric" => tr(MsgId::IntStyleNumeric),
        "note" => tr(MsgId::ListChildNote),
        "author" => tr(MsgId::ItemPaneAuthor),
        "label" => tr(MsgId::CiteStyleFormatLabel),
        _ => tr(MsgId::IntStyleAuthorDate),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn localized_manual_install_reason(
    reason: zn_updater::update_install::ManualInstallReason,
) -> String {
    use zn_updater::update_install::ManualInstallReason;
    match reason {
        ManualInstallReason::UnsupportedBuild => {
            zn_i18n::t(MsgId::SettingsUpdateManualUnsupported).to_string()
        }
        ManualInstallReason::NotAppImage => {
            zn_i18n::t(MsgId::SettingsUpdateManualNotAppImage).to_string()
        }
        ManualInstallReason::AppImageMissing(path) => zn_i18n::tf(
            MsgId::SettingsUpdateManualAppImageMissing,
            &[("path", zn_i18n::Arg::Ltr(&path))],
        ),
        ManualInstallReason::AppImageDirReadOnly(dir) => zn_i18n::tf(
            MsgId::SettingsUpdateManualAppImageReadOnly,
            &[("dir", zn_i18n::Arg::Ltr(&dir))],
        ),
        ManualInstallReason::NotMacAppBundle => {
            zn_i18n::t(MsgId::SettingsUpdateManualNotMacApp).to_string()
        }
        ManualInstallReason::MacAppTranslocated => {
            zn_i18n::t(MsgId::SettingsUpdateManualMacTranslocated).to_string()
        }
        ManualInstallReason::MacAppReadOnly(dir) => zn_i18n::tf(
            MsgId::SettingsUpdateManualMacReadOnly,
            &[("dir", zn_i18n::Arg::Ltr(&dir))],
        ),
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

/// The fields of study that CSL styles can name, apart from `generic-base` (any field).
const CSL_FIELDS: &[&str] = &[
    "anthropology", "astronomy", "biology", "botany", "chemistry", "communications", "engineering",
    "geography", "geology", "history", "humanities", "law", "linguistics", "literature", "math",
    "medicine", "philosophy", "physics", "political_science", "psychology", "science",
    "social_science", "sociology", "theology", "zoology",
];

const CSL_CATEGORIES: &[(&'static str, MsgId)] = &[
    ("all", MsgId::ListCompactAll),
    ("author-date", MsgId::IntStyleAuthorDate),
    ("numeric", MsgId::IntStyleNumeric),
    ("note", MsgId::ListChildNote),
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

const BUILT_IN_CAPABILITIES: &[(MsgId, MsgId)] = &[
    (
        MsgId::SettingsCapLibraryStorage,
        MsgId::SettingsCapLibraryStorageDesc,
    ),
    (
        MsgId::SettingsCapInstantSearch,
        MsgId::SettingsCapInstantSearchDesc,
    ),
    (
        MsgId::SettingsCapCitationFormatter,
        MsgId::SettingsCapCitationFormatterDesc,
    ),
    (
        MsgId::SettingsCapNotesLinks,
        MsgId::SettingsCapNotesLinksDesc,
    ),
    (MsgId::ItemPanePdfReader, MsgId::SettingsCapPdfReaderDesc),
    (
        MsgId::SettingsCapPdfAnnotations,
        MsgId::SettingsCapPdfAnnotationsDesc,
    ),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct BlockedPluginNotice {
    reason: String,
    url: Option<String>,
    hard: bool,
}

/// Values the page shows that cost file reads to get.
struct DiskReads {
    /// Attachment storage settings (folder, patterns, automatic rename/move).
    #[cfg(not(target_arch = "wasm32"))]
    attachment_storage: StorageView,
    /// The linked file base directory: Zotero's, a custom folder, or none.
    #[cfg(not(target_arch = "wasm32"))]
    attachment_base_dir: BaseDirInfo,
    citeproc_js_status: CiteprocJsStatus,
    web_extractors: zn_ui_state::WebExtractorsStatus,
    #[cfg(not(target_arch = "wasm32"))]
    library_copies: Vec<zn_ui_state::LibraryCopyRow>,
    #[cfg(not(target_arch = "wasm32"))]
    backs_up_before_sync: bool,
    #[cfg(not(target_arch = "wasm32"))]
    backups_exclude_cache_data: bool,
}

impl DiskReads {
    fn read(s: &AppState) -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            attachment_storage: s.attachment_storage(),
            #[cfg(not(target_arch = "wasm32"))]
            attachment_base_dir: s.attachment_base_dir(),
            citeproc_js_status: s.citeproc_js_status(),
            web_extractors: s.web_extractors_status(),
            #[cfg(not(target_arch = "wasm32"))]
            library_copies: s.library_copies(&s.db_path),
            #[cfg(not(target_arch = "wasm32"))]
            backs_up_before_sync: s.backs_up_before_sync(),
            #[cfg(not(target_arch = "wasm32"))]
            backups_exclude_cache_data: s.backups_exclude_cache_data(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct SettingsSnapshot {
    db_path: String,
    /// Zinc's own folder for the files it stores.
    stored_files_dir: Option<String>,
    disk: Rc<DiskReads>,
    is_demo: bool,
    total_items: i64,
    collections_count: usize,
    tags_count: usize,

    left_open: bool,
    right_open: bool,
    show_menubar: bool,
    reopen_tabs: bool,
    ask_before_trash: bool,
    custom_titlebar: bool,
    sidebar_section_order: Vec<zn_ui_state::SidebarSection>,
    library_section_open: bool,
    collections_section_open: bool,
    tags_section_open: bool,
    show_auto_tags: bool,
    elastic_scrolling: bool,
    pointer_glow: bool,
    touchpad_scroll_scale: f32,

    qmode: QuickSearchMode,
    view_mode: ViewMode,
    cards: CardViewConfig,
    itempane_header_mode: ItemPaneHeaderMode,
    prepare_previews: PreparePreviews,
    agent_files_section: bool,
    group_by: GroupBy,

    settings_section: SectionId,
    settings_query: String,
    ui_locale: Option<String>,
    #[allow(dead_code, reason = "compared in PartialEq to invalidate snapshot on locale switch")]
    locale_generation: u64,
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
    style_list_sort: StyleSort,
    style_list_group: StyleGroupBy,
    style_list_field: Option<&'static str>,
    citeproc_js_installing: bool,
    citeproc_js_error: Option<String>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    universal_picker_hotkey_enabled: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    universal_picker_hotkey: String,
    universal_picker_default_format: zn_doc_cite::UniversalCiteFormat,
    universal_picker_latex_command: String,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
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
    #[cfg(not(target_arch = "wasm32"))]
    pdf_open_with: zn_ui_state::PdfOpenWith,
    #[cfg(not(target_arch = "wasm32"))]
    pdf_app: Option<String>,
    graphics_mode: GraphicsMode,
    pdf_gpu_rendering: bool,
    #[cfg(not(target_arch = "wasm32"))]
    embeddings_gpu: bool,
    #[cfg(not(target_arch = "wasm32"))]
    onnx_gpu: bool,

    auto_attach_pdfs: bool,
    auto_tag: bool,
    native_note_editor: bool,
    openurl_resolver: String,
    sync_status: SyncState,
    /// What the running sync is doing.
    sync_progress: Option<String>,
    /// The zotero.org account this library is linked to, and its sync settings.
    pub(crate) zotero_sync: zn_ui_state::ZoteroSyncAccount,
    plugins: Vec<InstalledPluginInfo>,
    #[allow(dead_code)]
    plugin_blocklist_len: usize,
    #[allow(dead_code)]
    plugin_blocklist_hash: u64,
    blocked_plugins: Vec<Option<BlockedPluginNotice>>,
    service_status: ServiceStatus,
    integrations_status: zn_engine_ctl::integrations::IntegrationsStatus,
    integrations_loaded: bool,
    integrations_busy: Option<String>,
    terminal_command: zn_engine_ctl::terminal_command::TerminalCommand,
    ai_skill: zn_engine_ctl::ai_skill::AiSkill,
    prompt_missing_connectors: bool,
    semantic_enabled: bool,
    semantic_index_pdf_chunks: bool,
    semantic_model_name: String,
    semantic_indexing: bool,
    semantic_indexed_items: usize,
    semantic_indexed_chunks: usize,
    semantic_index_bytes: u64,
    semantic_endpoint_url: String,
    semantic_local_model_compiled: bool,
    semantic_model_downloaded: bool,
    semantic_legacy_model_needs_redownload: bool,
    semantic_model_downloading: bool,
    semantic_backend_label: String,
    ai_chat_enabled: bool,
    other_ai_apps: bool,
    word_addin_follows_ai_switch: Option<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    proxy_config: ProxyConfig,
}

impl SettingsSnapshot {
    fn from_state(s: &AppState, disk: Rc<DiskReads>) -> Self {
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
            #[cfg(not(target_arch = "wasm32"))]
            stored_files_dir: s.stored_files_dir(),
            #[cfg(target_arch = "wasm32")]
            stored_files_dir: None,
            disk,
            is_demo: s.is_demo,
            total_items: s.total_items,
            collections_count: s.collections.len(),
            tags_count: s.tags.len(),
            left_open: s.left_open,
            right_open: s.right_open,
            show_menubar: s.show_menubar,
            reopen_tabs: s.reopen_tabs,
            ask_before_trash: s.ask_before_trash,
            custom_titlebar: s.custom_titlebar,
            sidebar_section_order: s.shown_sidebar_sections(),
            library_section_open: s.library_section_open,
            collections_section_open: s.collections_section_open,
            tags_section_open: s.tags_section_open,
            show_auto_tags: s.show_auto_tags,
            elastic_scrolling: s.elastic_scrolling,
            pointer_glow: s.pointer_glow,
            touchpad_scroll_scale: s.touchpad_scroll_scale,
            qmode: s.qmode,
            view_mode: s.view_mode,
            cards: s.card_view_config(),
            itempane_header_mode: s.itempane_header_mode,
            prepare_previews: s.prepare_previews,
            agent_files_section: s.agent_files_section,
            group_by: s.group_by,
            settings_section: SectionId::from_str_or_default(&s.settings_section),
            settings_query: s.settings_query.clone(),
            ui_locale: s.ui_locale.clone(),
            locale_generation: zn_i18n::active_generation(),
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
            style_list_sort: s.style_list_sort,
            style_list_group: s.style_list_group,
            style_list_field: s.style_list_field,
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
            #[cfg(not(target_arch = "wasm32"))]
            pdf_open_with: s.pdf_open_with,
            #[cfg(not(target_arch = "wasm32"))]
            pdf_app: s.pdf_app.clone(),
            graphics_mode: s.graphics_mode,
            pdf_gpu_rendering: s.pdf_gpu_rendering,
            #[cfg(not(target_arch = "wasm32"))]
            embeddings_gpu: s.embeddings_gpu,
            #[cfg(not(target_arch = "wasm32"))]
            onnx_gpu: s.onnx_gpu,
            auto_attach_pdfs: s.auto_attach_pdfs,
            auto_tag: s.auto_tag,
            native_note_editor: s.native_note_editor,
            openurl_resolver: s.openurl_resolver.clone(),
            sync_status: s.sync_status.clone(),
            sync_progress: s.web_sync.progress().map(|p| p.label.clone()),
            zotero_sync: s.zotero_sync_account(),
            plugins: s.plugins.plugins.clone(),
            plugin_blocklist_len,
            plugin_blocklist_hash,
            blocked_plugins,
            service_status: s.service_status.clone(),
            integrations_status: s.integrations_status.clone(),
            integrations_loaded: s.integrations_loaded,
            integrations_busy: s.integrations_busy.clone(),
            terminal_command: s.terminal_command,
            ai_skill: s.ai_skill,
            prompt_missing_connectors: s.zotero_compat_settings().prompt_missing_connectors,
            semantic_enabled: s.semantic.enabled,
            semantic_index_pdf_chunks: s.semantic.index_pdf_chunks,
            semantic_model_name: s.semantic.model_name.clone(),
            semantic_indexing: s.semantic.indexing,
            semantic_indexed_items: s.semantic.indexed_items,
            semantic_indexed_chunks: s.semantic.indexed_chunks,
            semantic_index_bytes: s.semantic.index_bytes,
            semantic_endpoint_url: s.semantic.endpoint_url.clone(),
            semantic_local_model_compiled: s.semantic.local_model_compiled,
            semantic_model_downloaded: s.semantic.model_downloaded,
            semantic_legacy_model_needs_redownload: s.semantic.legacy_model_needs_redownload,
            semantic_model_downloading: s.semantic.model_downloading,
            semantic_backend_label: s.semantic.active_backend_label.clone(),
            ai_chat_enabled: s.ai_chat.enabled,
            other_ai_apps: s.other_ai_apps,
            word_addin_follows_ai_switch: s.word_addin_follows_ai_switch,
            #[cfg(not(target_arch = "wasm32"))]
            proxy_config: s.proxy_config().clone(),
        }
    }
}

pub struct SettingsView {
    state: Entity<AppState>,
    /// Kept between redraws so scrolling reads no files. Dropped whenever the library state
    /// changes, which opening Settings and every action that changes these values do.
    disk_reads: Option<Rc<DiskReads>>,
    /// The backup the person is asked about before Zinc goes back to it.
    #[cfg(not(target_arch = "wasm32"))]
    confirm_restore: Option<PathBuf>,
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
    #[cfg(not(target_arch = "wasm32"))]
    agent_folder_input: Entity<ZnTextInput>,
    shortcuts_filter_input: Entity<ZnTextInput>,
    /// The zotero.org API key field in Settings > Sync (empty once a key is sent).
    pub(crate) zotero_key_input: Entity<ZnTextInput>,
    pub(crate) webdav_address_input: Entity<ZnTextInput>,
    pub(crate) webdav_user_input: Entity<ZnTextInput>,
    pub(crate) webdav_password_input: Entity<ZnTextInput>,
    _password_hint_subs: [Subscription; 3],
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
            let ph = tr(MsgId::SettingsSearchPlaceholder);
            ZnTextInput::new(ph.clone(), cx)
                .with_value(initial_query)
                .with_transparent_bg()
                .with_font_size(13.0)
                .with_search_role()
                .with_aria_label(ph)
        });
        let search_for_locale = search_input.clone();
        let mut last_search_locale_gen = zn_i18n::active_generation();
        cx.observe(&state, move |_this, _st, cx| {
            let cur_gen = zn_i18n::active_generation();
            if cur_gen != last_search_locale_gen {
                last_search_locale_gen = cur_gen;
                let ph = tr(MsgId::SettingsSearchPlaceholder);
                search_for_locale.update(cx, |inp, cx| inp.set_placeholder(ph, cx));
            }
        })
        .detach();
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
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SettingsSearchInstalledStylesPh),
                cx,
            )
            .with_transparent_bg()
            .with_font_size(12.5)
            .with_search_role()
            .with_aria_label(tr(MsgId::SettingsSearchStylesAria))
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
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SettingsFilterShortcutsPh),
                cx,
            )
            .with_transparent_bg()
            .with_font_size(12.5)
        });
        #[cfg(not(target_arch = "wasm32"))]
        let (folder_pattern_input, name_pattern_input, agent_folder_input, folder_pattern_sub, name_pattern_sub, agent_folder_sub) = {
            let (initial_folder_pattern, initial_name_pattern, initial_agent_folder) = {
                let view = state.read(cx).attachment_storage();
                (view.subfolder, view.file_pattern, view.agent_folder)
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
            let agent_folder_input = cx.new(|cx| {
                ZnTextInput::new(zn_ui_state::DEFAULT_AGENT_FOLDER, cx)
                    .with_value(initial_agent_folder)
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
            let agent_folder_sub = cx.subscribe(
                &agent_folder_input,
                |this, _, event: &TextInputEvent, cx| hot_call(|| match event {
                    TextInputEvent::Submit(text) => {
                        let value = text.clone();
                        this.state.update(cx, |s, cx| {
                            s.save_attachment_storage(
                                StoragePatch {
                                    agent_folder: Some(value),
                                    ..Default::default()
                                },
                                cx,
                            );
                        });
                    }
                    _ => cx.notify(),
                }),
            );
            (folder_pattern_input, name_pattern_input, agent_folder_input, folder_pattern_sub, name_pattern_sub, agent_folder_sub)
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
            this.disk_reads = None;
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
            ZnTextInput::new(zn_ui_theme::tr(zn_i18n::MsgId::SettingsPasteZoteroKeyPh), cx)
                .with_bordered()
                .with_font_size(12.5)
        });
        let sync_settings = state.read(cx).zotero_sync_account().settings;
        let webdav_address_input = cx.new(|cx| {
            ZnTextInput::new("https://cloud.example.com/remote.php/dav/files/ada", cx)
                .with_value(sync_settings.webdav_url)
                .with_aria_label(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWebdavAddressAria))
                .with_bordered()
                .with_font_size(12.5)
        });
        let webdav_user_input = cx.new(|cx| {
            ZnTextInput::new(tr(MsgId::SettingsLabelUserName), cx)
                .with_value(sync_settings.webdav_user)
                .with_aria_label(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWebdavUserAria))
                .with_bordered()
                .with_font_size(12.5)
        });
        let webdav_password_input = cx.new(|cx| {
            ZnTextInput::new(tr(MsgId::SettingsLabelPassword), cx)
                .with_password()
                .with_aria_label(zn_ui_theme::tr(zn_i18n::MsgId::SettingsWebdavPassAria))
                .with_bordered()
                .with_font_size(12.5)
        });
        let update_password_hint = {
            let state = state.clone();
            let address = webdav_address_input.clone();
            let user = webdav_user_input.clone();
            let password = webdav_password_input.clone();
            move |cx: &mut App| {
                crate::sync_section::update_password_hint(&state, &address, &user, &password, cx);
            }
        };
        update_password_hint(cx);
        let password_hint_subs = [
            cx.observe(&state, {
                let update = update_password_hint.clone();
                move |_, _, cx| update(cx)
            }),
            cx.observe(&webdav_address_input, {
                let update = update_password_hint.clone();
                move |_, _, cx| {
                    update(cx);
                    cx.notify();
                }
            }),
            cx.observe(&webdav_user_input, move |_, _, cx| update_password_hint(cx)),
        ];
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
            disk_reads: None,
            #[cfg(not(target_arch = "wasm32"))]
            confirm_restore: None,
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
            webdav_address_input,
            webdav_user_input,
            webdav_password_input,
            _password_hint_subs: password_hint_subs,
            #[cfg(not(target_arch = "wasm32"))]
            folder_pattern_input,
            #[cfg(not(target_arch = "wasm32"))]
            name_pattern_input,
            #[cfg(not(target_arch = "wasm32"))]
            agent_folder_input,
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
                #[cfg(not(target_arch = "wasm32"))]
                agent_folder_sub,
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
            ShortcutNotice::InUse { other, .. } => {
                tr_args(MsgId::SettingsShortcutsInUse, &[("other", other.id)]).to_string()
            }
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
            let label = Self::shortcut_command_label_tr(other.id, other.label);
            self.state.update(cx, |s, cx| {
                s.toast(
                    tr_args(
                        MsgId::SettingsShortcutsClearedTitle,
                        &[("label", label.as_ref())],
                    ),
                    Some(tr(MsgId::SettingsShortcutsClearedChoose).to_string()),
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
            let label = Self::shortcut_command_label_tr(first.id, first.label);
            self.state.update(cx, |s, cx| {
                s.toast(
                    tr_args(
                        MsgId::SettingsShortcutsClearedTitle,
                        &[("label", label.as_ref())],
                    ),
                    Some(tr(MsgId::SettingsShortcutsClearedReassigned).to_string()),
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
        prompt: SharedString,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories,
            multiple: false,
            prompt: Some(prompt),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |view, cx| {
                        view.confirm_uninstall_plugin = None;
                        view.state.update(cx, |s, cx| {
                            s.install_plugin_from_path_async(path.clone(), cx);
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
                tr(MsgId::ChromePluginPickBoth),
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
            tr(MsgId::ChromePluginPickPackage),
            cx,
        );
    }

    pub(crate) fn browse_install_plugin_folder(&mut self, cx: &mut Context<Self>) {
        self.browse_install_plugin_with_options(false, true, tr(MsgId::ChromePluginPickFolder), cx);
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
                    tr(MsgId::SettingsThemeInvalidHex),
                    Some(tr(MsgId::SettingsThemeHexHintPrimary).to_string()),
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
                    tr(MsgId::SettingsThemeInvalidHex),
                    Some(tr(MsgId::SettingsThemeHexHintSecondary).to_string()),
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
            Some((tr(MsgId::SettingsThemeCopiedJson).to_string(), false));
        cx.notify();
    }

    fn paste_custom_theme_json(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            self.custom_theme_open = true;
            self.custom_theme_status =
                Some((tr(MsgId::SettingsThemeClipboardNotJson).to_string(), true));
            cx.notify();
            return;
        };
        if text.trim().is_empty() {
            self.custom_theme_open = true;
            self.custom_theme_status =
                Some((tr(MsgId::SettingsThemeClipboardNotJson).to_string(), true));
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
            prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::SettingsImportThemeJson)),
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
                    Err(err) => {
                        let err_s = err.to_string();
                        (
                            tr_args(MsgId::SettingsThemeReadErr, &[("err", err_s.as_str())])
                                .to_string(),
                            true,
                        )
                    }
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
                        (
                            tr_args(MsgId::SettingsThemeExported, &[("name", name)]).to_string(),
                            false,
                        )
                    }
                    Err(err) => {
                        let err_s = err.to_string();
                        (
                            tr_args(MsgId::SettingsThemeWriteErr, &[("err", err_s.as_str())])
                                .to_string(),
                            true,
                        )
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_custom_theme(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| s.clear_custom_theme(cx));
        self.custom_theme_status =
            Some((tr(MsgId::SettingsThemeClearedOverrides).to_string(), false));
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
                    tr(MsgId::SettingsProxyBadAddr),
                    Some(tr(MsgId::SettingsProxyAddrHint).to_string()),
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
                    tr(MsgId::SettingsProxyAlreadyListed),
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
            cx.notify();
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
            cx.notify();
        });
        cx.notify();
    }

    fn reset_appearance(&mut self, cx: &mut Context<Self>) {
        self.open_dropdown = None;
        self.custom_theme_status = None;
        let (accent, journal) = self.state.update(cx, |s, cx| {
            s.reset_appearance_defaults(cx);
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
            .zip(BUILTIN_CSL_INFO.iter())
            .map(|(&(id, title, cat, kw), (fields, updated))| CslStyleItem {
                id: id.to_owned(),
                title: title.to_owned(),
                category: cat.to_owned(),
                keywords: kw.to_owned(),
                is_custom: false,
                fields: fields.clone(),
                updated: updated.clone(),
            })
            .collect();

        for custom in &self.csl_custom_styles {
            if let Some(slot) = out.iter_mut().find(|s| s.id == custom.id) {
                *slot = custom.clone();
            } else {
                out.push(custom.clone());
            }
        }
        out.sort_by_cached_key(|s| s.title.to_lowercase());
        out
    }

    fn style_field_chip(&self, current: Option<&'static str>, theme: &ThemeTokens) -> gpui::AnyElement {
        let mut options = vec![(None, tr(MsgId::SettingsCiteAllFields))];
        options.extend(CSL_FIELDS.iter().map(|f| (Some(*f), format_repo_field(f).into())));
        self.style_list_chip(
            "settings-csl-field",
            "filter",
            MsgId::SettingsCiteField,
            current,
            None,
            &options,
            MenuAction::SetStyleListField,
            theme,
        )
    }

    fn style_group_chip(&self, current: StyleGroupBy, theme: &ThemeTokens) -> gpui::AnyElement {
        let options = [
            (StyleGroupBy::None, tr(MsgId::GroupNone)),
            (StyleGroupBy::Field, tr(MsgId::SettingsCiteField)),
            (StyleGroupBy::Type, tr(MsgId::SettingsCiteGroupType)),
        ];
        self.style_list_chip(
            "settings-csl-group",
            "layout-panel-top",
            MsgId::ToolbarGroupBy,
            current,
            StyleGroupBy::None,
            &options,
            MenuAction::SetStyleListGroup,
            theme,
        )
    }

    fn style_sort_chip(&self, current: StyleSort, theme: &ThemeTokens) -> gpui::AnyElement {
        let options = [
            (StyleSort::NameAsc, tr(MsgId::StateCollSortNameAsc)),
            (StyleSort::NameDesc, tr(MsgId::StateCollSortNameDesc)),
            (StyleSort::Updated, tr(MsgId::SettingsCiteSortUpdated)),
        ];
        self.style_list_chip(
            "settings-csl-sort",
            "arrow-down-up",
            MsgId::ToolbarSortBy,
            current,
            StyleSort::NameAsc,
            &options,
            MenuAction::SetStyleListSort,
            theme,
        )
    }

    /// A chip above the installed styles that opens a menu of `options`.
    #[allow(clippy::too_many_arguments)]
    fn style_list_chip<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        symbol: &'static str,
        name: MsgId,
        current: T,
        default: T,
        options: &[(T, SharedString)],
        action: fn(T) -> MenuAction,
        theme: &ThemeTokens,
    ) -> gpui::AnyElement {
        // "None" and "All fields" would say little: a filter or grouping that is off shows its name.
        let value = if current == default && name != MsgId::ToolbarSortBy {
            tr(name)
        } else {
            options
                .iter()
                .find(|(v, _)| *v == current)
                .map(|(_, label)| match name {
                    MsgId::ToolbarGroupBy => format!("{}: {label}", tr(MsgId::ToolbarGroup)).into(),
                    _ => label.clone(),
                })
                .unwrap_or_default()
        };
        let mut items = vec![PopupMenuItem::Heading(tr(name).to_string())];
        items.extend(options.iter().map(|(v, label)| PopupMenuItem::Action {
            label: label.to_string(),
            icon: None,
            shortcut: None,
            checked: *v == current,
            danger: false,
            disabled: false,
            action: action(*v),
        }));
        let state = self.state.clone();
        menu_chip(id, symbol, tr(name), value, current != default, theme, move |ev, _window, cx| {
            state.update(cx, |st, cx| st.open_popup_menu(ev.position(), 180., items.clone(), cx));
        })
        .into_any_element()
    }

    fn switch_csl_picker_tab(&mut self, tab: CslPickerTab, cx: &mut Context<Self>) {
        if self.csl_picker_tab == tab {
            return;
        }
        self.csl_picker_tab = tab;
        self.state.update(cx, |s, cx| s.clear_style_preview(cx));
        self.csl_visible_limit = CSL_PAGE_SIZE;
        let placeholder = match tab {
            CslPickerTab::Installed => tr(MsgId::SettingsSearchInstalledStylesPh),
            CslPickerTab::Online => tr(MsgId::SettingsCiteSearchOnlinePh),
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
                                tr_args(
                                    MsgId::SettingsCiteInstalledTitle,
                                    &[("title", chosen_title.as_str())],
                                ),
                                Some(tr(MsgId::SettingsCiteNowActive).to_string()),
                                ToastKind::Success,
                                cx,
                            );
                        });
                    }
                    Err(err) => {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsCiteInstallErrTitle,
                                    &[("title", style_title.as_str())],
                                ),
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
                    tr(MsgId::SettingsCiteOpenRepoErr),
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
                    tr(MsgId::SettingsCiteChooseCslTitle),
                    Some(tr(MsgId::SettingsCiteChooseCslBody).to_string()),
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
                let target_s = target_dir.display().to_string();
                self.state.update(cx, |s, cx| {
                    s.cite_style = style_id;
                    s.refresh_cite_preview(cx);
                    s.save_prefs_now();
                    s.toast(
                        tr_args(
                            MsgId::SettingsCiteInstalledTitle,
                            &[("title", style_title.as_str())],
                        ),
                        Some(
                            tr_args(MsgId::SettingsCiteCopiedTo, &[("path", target_s.as_str())])
                                .to_string(),
                        ),
                        ToastKind::Success,
                        cx,
                    );
                });
                cx.notify();
            }
            Err(err) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        tr(MsgId::SettingsCiteInstallCslErr),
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

    fn use_velopack_updater() -> bool {
        #[cfg(all(feature = "velopack", not(target_arch = "wasm32")))]
        {
            zn_updater::velopack_update::active_for_current_install()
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
            let Some(current) = zn_updater::updater::installed_version() else {
                if quiet {
                    return;
                }
                // A development build has no version.txt, so it cannot tell whether a release is newer.
                self.update_state = UpdateUiState::NoFeed;
                self.state.update(cx, |s, cx| {
                    s.toast(
                        zinc_version_label(),
                        Some(tr(MsgId::SettingsUpdateDevNoSelfUpdate).to_string()),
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
                return zn_updater::velopack_update::check_for_update(&channel_key);
            }
            let current = current.unwrap_or_default();
            zn_updater::updater::check_for_update(current, &channel_key)
        });

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome = bg.await;
            let _ = this.update(cx, |view, cx| {
                match outcome {
                    zn_updater::updater::UpdateCheckOutcome::UpToDate => {
                        view.update_state = UpdateUiState::UpToDate;
                        if !quiet {
                        let ver = zinc_version_label();
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                tr_args(
                                    MsgId::SettingsUpdateUpToDateVer,
                                    &[("version", ver.as_str())],
                                ),
                                Some(
                                    tr_args(
                                        MsgId::SettingsUpdateNewestOnChannel,
                                        &[("channel", channel_label.as_ref())],
                                    )
                                    .to_string(),
                                ),
                                ToastKind::Success,
                                cx,
                            );
                        });
                        }
                    }
                    zn_updater::updater::UpdateCheckOutcome::UpdateAvailable(manifest) => {
                        let ver = zn_updater::updater::display_version(&manifest.version);
                        #[cfg(not(target_arch = "wasm32"))]
                        let manual_only = if use_velopack {
                            false
                        } else {
                            zn_updater::update_install::manual_install_reason_kind(&manifest).is_some()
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
                                tr_args(
                                    MsgId::SettingsUpdateAvailableVer,
                                    &[("version", ver.as_str())],
                                ),
                                Some(tr(MsgId::SettingsUpdateAvailableBody).to_string()),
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
                    zn_updater::updater::UpdateCheckOutcome::NoFeedConfigured => {
                        view.update_state = UpdateUiState::NoFeed;
                        if !quiet {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                zinc_version_label(),
                                Some(tr(MsgId::SettingsUpdateOffCopy).to_string()),
                                ToastKind::Info,
                                cx,
                            );
                        });
                        }
                    }
                    zn_updater::updater::UpdateCheckOutcome::Error(err) => {
                        let friendly = friendly_update_error(&err);
                        view.update_state = UpdateUiState::Error(friendly.clone());
                        if !quiet {
                        view.state.update(cx, |s, cx| {
                            s.toast(
                                tr(MsgId::SettingsUpdateCheckErr),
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
        manifest: zn_updater::updater::UpdateManifest,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.update_state, UpdateUiState::Downloading { .. }) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let use_velopack = Self::use_velopack_updater();
        let display_ver = zn_updater::updater::display_version(&manifest.version);
        let total_prog = manifest.size;
        self.update_state = UpdateUiState::Downloading {
            manifest: manifest.clone(),
            received: 0,
            total: total_prog,
        };
        self.state.update(cx, |s, cx| {
            s.update_notification_with_phase(
                tr_args(
                    MsgId::SettingsUpdateDownloadingTitle,
                    &[("version", display_ver.as_str())],
                ),
                Some(tr(MsgId::SettingsUpdateDownloadingBody).to_string()),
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
            zn_updater::updater::default_updates_dir()
        } else {
            zn_updater::update_install::download_dir(&manifest)
        };
        #[cfg(target_arch = "wasm32")]
        let dest_dir = zn_updater::updater::default_updates_dir();
        let manifest_for_install = manifest.clone();
        // The download thread counts bytes; the view reads the count a few times a second.
        let received = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let received_bg = received.clone();
        let bg = cx.background_executor().spawn(async move {
            #[cfg(all(feature = "velopack", not(target_arch = "wasm32")))]
            if use_velopack {
                return zn_updater::velopack_update::download_update(&mut |r, _| {
                    received_bg.store(r, std::sync::atomic::Ordering::Relaxed);
                });
            }
            zn_updater::updater::download_verified_update(&manifest, &dest_dir, &mut |r, _| {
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
                            zn_updater::update_install::manual_install_reason_kind(
                                &manifest_for_install,
                            )
                            .map(localized_manual_install_reason)
                        };
                        #[cfg(target_arch = "wasm32")]
                        let manual_reason =
                            Some(tr(MsgId::SettingsUpdateBrowserUnavailable).to_string());
                        let detail = if manual_reason.is_some() {
                            tr(MsgId::SettingsUpdateManualInstallHint)
                        } else {
                            tr(MsgId::SettingsUpdateRestartToFinish)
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
                                tr_args(
                                    MsgId::SettingsUpdateReadyVer,
                                    &[("version", display_ver.as_str())],
                                ),
                                Some(detail.to_string()),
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
                                tr(MsgId::SettingsUpdateDownloadErr),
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
        manifest: zn_updater::updater::UpdateManifest,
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
            Ok(_) => {}
            Err(err) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        tr(MsgId::SettingsErrOpenFolder),
                        Some(format!("{}: {err}", dir.display())),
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
            Ok(_) => {}
            Err(err) => {
                self.state.update(cx, |s, cx| {
                    s.toast(
                        tr(MsgId::SettingsErrOpenConnectorPage),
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
                            Ok(()) => Err(tr(MsgId::SettingsDbVerifyFormatErr).to_string()),
                            Err(e) => {
                                let err_s = e.to_string();
                                Err(tr_args(MsgId::SettingsDbReadErr, &[("err", err_s.as_str())])
                                    .to_string())
                            }
                        }
                    }
                    Err(e) => {
                        let err_s = e.to_string();
                        Err(tr_args(MsgId::SettingsDbOpenErr, &[("err", err_s.as_str())])
                            .to_string())
                    }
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
                let items_s = format_number(items);
                let cols_s = format_number(cols as i64);
                let tags_s = format_number(tags as i64);
                let summary = match file_bytes {
                    Some(bytes) => {
                        let kb_s = format!("{:.1}", (bytes as f64) / 1024.0);
                        tr_args(
                            MsgId::SettingsDbVerifiedSummary,
                            &[("items", items_s.as_str()), ("kb", kb_s.as_str())],
                        )
                        .to_string()
                    }
                    None => tr_args(
                        MsgId::SettingsDbVerifiedDemoSummary,
                        &[("items", items_s.as_str())],
                    )
                    .to_string(),
                };
                self.db_verify_status = Some((true, summary));
                self.state.update(cx, |s, cx| {
                    s.toast(
                        tr(MsgId::SettingsDbVerifiedTitle),
                        Some(
                            tr_args(
                                MsgId::SettingsDbVerifiedBody,
                                &[
                                    ("items", items_s.as_str()),
                                    ("collections", cols_s.as_str()),
                                    ("tags", tags_s.as_str()),
                                ],
                            )
                            .to_string(),
                        ),
                        ToastKind::Success,
                        cx,
                    );
                });
            }
            Err(err) => {
                self.db_verify_status =
                    Some((false, tr(MsgId::SettingsDbIntegrityFailed).to_string()));
                self.state.update(cx, |s, cx| {
                    s.toast(
                        tr(MsgId::SettingsDbVerificationFailed),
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
        let state = self.state.read(cx);
        let disk = self
            .disk_reads
            .get_or_insert_with(|| Rc::new(DiskReads::read(state)));
        let snap = SettingsSnapshot::from_state(state, Rc::clone(disk));
        if matches!(
            snap.settings_section,
            SectionId::Integrations | SectionId::Ai
        ) && !snap.integrations_loaded
        {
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
            .id("settings-root")
            .role(Role::Region)
            .aria_label(tr(MsgId::SettingsTitle))
            .on_key_down(cx.listener(|_this, ev: &KeyDownEvent, window, cx| {
                if let Some(reverse) = is_tab_key(&ev.keystroke) {
                    cx.stop_propagation();
                    if reverse {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                }
            }))
            .relative()
            .flex()
            .flex_row_dir(theme.dir)
            .size_full()
            .min_w_0()
            .bg(theme.background)
            .font_family(theme.font_sans.clone())
            .with_locale_fallbacks(&theme.font_fallbacks)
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
                    .flex_row_dir(theme.dir)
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
            .role(Role::TabList)
            .aria_label(tr(MsgId::SettingsSectionsAria))
            .w(px(236.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(2.))
            .border_e_1(theme.dir)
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
                        .text_start(theme.dir)
                        .child(tr(MsgId::SettingsTitle).to_uppercase()),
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
            let nav_ring = focus_ring_shadows(theme);
            let sec_label = localized_section_label(sec.id);

            let mut item = div()
                .id(SharedString::from(format!(
                    "settings-nav-{}",
                    sec.id.as_str()
                )))
                .role(Role::Tab)
                .aria_label(sec_label.clone())
                .aria_selected(active)
                .flex()
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(8.))
                .rounded(px(theme.radius_md))
                .px(px(8.))
                .py(px(6.))
                .when(active, |d| d.bg(theme.accent))
                .when(dim, |d| d.opacity(0.4).cursor_default())
                .when(!dim, |d| {
                    d.tab_index(0)
                        .cursor_pointer()
                        .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                        .focus_visible(move |s| s.shadow(nav_ring))
                        // In a narrow window the list closes: the release must not reach what is behind.
                        .click_timing(if self.mobile_nav_open {
                            ClickTiming::Release
                        } else {
                            ClickTiming::Press
                        })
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
                        .text_start(theme.dir)
                        .child(sec_label),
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
            .flex_row_dir(theme.dir)
            .items_center()
            .gap(px(8.))
            .max_w(px(560.))
            .flex_1()
            .min_w_0()
            .h(px(theme.fixed_height(30.)))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .px(px(8.))
            .child(icon("search", 14., theme.muted_foreground))
            .child(div().flex_1().min_w_0().child(self.search_input.clone()));

        if has_query {
            search_box = search_box.child(
                icon_button("settings-search-clear", "x", 22., 13., false, false, theme)
                    .aria_label(tr(MsgId::SettingsClearSearchAria))
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.clear_search(cx);
                    })),
            );
        }

        let mut bar = div()
            .flex()
            .flex_row_dir(theme.dir)
            .flex_none()
            .items_center()
            .gap(px(if is_narrow { 8. } else { 12. }))
            .border_b_1()
            .border_color(theme.border)
            .px(px(if is_narrow { 12. } else { 24. }))
            .py(px(10.));

        if is_narrow {
            let active_meta = section_meta(snap.settings_section);
            let toggle_ring = focus_ring_shadows(theme);
            bar = bar.child(
                div()
                    .id("settings-mobile-nav-toggle")
                    .tab_index(0)
                    .role(Role::Button)
                    .aria_label(zn_ui_theme::tf(
                MsgId::SettingsSectionAria,
                &[("section", zn_i18n::Arg::Text(&localized_section_label(active_meta.id)))],
            ))
                    .aria_expanded(self.mobile_nav_open)
                    .flex()
                    .flex_none()
                    .h(px(theme.fixed_height(30.)))
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .px(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .focus_visible(move |s| s.shadow(toggle_ring))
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
                            .child(localized_section_label(active_meta.id)),
                    ),
            );
        }

        bar = bar.child(search_box);

        if searching {
            let n_s = total_matches.to_string();
            let label = tr_plural(
                MsgId::SettingsMatchCount,
                total_matches as u64,
                &[("n", n_s.as_str())],
            );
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

        if shown_sections.is_empty() {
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
                            .child(tf(
                                MsgId::SettingsNoMatches,
                                &[("query", Arg::Text(snap.settings_query.trim()))],
                            )),
                    )
                    .child(
                        button(
                            "settings-clear-empty",
                            zn_ui_theme::tr(zn_i18n::MsgId::ListClearSearch),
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
                let sec_title = localized_section_label(sec_id);
                let sec_desc = localized_section_description(sec_id);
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
                            .text_start(theme.dir)
                            .child(sec_title),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .text_start(theme.dir)
                            .child(sec_desc),
                    );
                let moved = match sec_id {
                    _ if searching => None,
                    SectionId::General => Some(tr(MsgId::SettingsMovedSemanticToAi)),
                    SectionId::Integrations => Some(tr(MsgId::SettingsMovedAiChatToAi)),
                    SectionId::Plugins => Some(tr(MsgId::SettingsMovedPluginTools)),
                    _ => None,
                };
                if let Some(text) = moved {
                    sec_col = sec_col.child(self.render_ai_page_link(text, theme, cx));
                }
                sec_col = sec_col.child(card);

                container = container.child(sec_col);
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

    /// One line about settings that are on the AI page, with a link to it.
    fn render_ai_page_link(
        &self,
        text: SharedString,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let ring = focus_ring_shadows(theme);
        div()
            .mt(px(8.))
            .flex()
            .flex_row_dir(theme.dir)
            .flex_wrap()
            .items_center()
            .gap_x(px(4.))
            .text_size(px(12. * theme.scale))
            .text_color(theme.muted_foreground)
            .child(text)
            .child(
                div()
                    .id("settings-open-ai-page")
                    .debug_selector(|| "settings-open-ai-page".into())
                    .role(Role::Link)
                    .aria_label(tr(MsgId::SettingsOpenAiPageAria))
                    .tab_index(0)
                    .rounded(px(theme.radius_sm))
                    .cursor_pointer()
                    .text_color(theme.primary)
                    .hover(|s| s.underline())
                    .focus_visible(move |s| s.shadow(ring))
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.select_section(SectionId::Ai, cx);
                    }))
                    .child(tr(MsgId::SettingsAiPageLink)),
            )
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
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .px(px(16.));

        let mut last_group: Option<&'static str> = None;

        for (idx, meta) in rows.iter().enumerate() {
            if meta.group != last_group {
                if let Some(group_name) = meta.group {
                    let g_lbl = localized_group_label(group_name);
                    card = card.child(group_heading(g_lbl.as_ref(), theme));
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
        let l_teal = tr(MsgId::SettingsChoiceTeal);
        let l_accent = tr(MsgId::SettingsChoiceAccent);
        let l_muted = tr(MsgId::SettingsChoiceMuted);
        let l_custom = tr(MsgId::SettingsCustom);
        let seg = segmented(
            "settings-journal-color",
            snap.journal_color_style,
            &[
                (JournalColorStyle::Teal, l_teal.as_ref()),
                (JournalColorStyle::Accent, l_accent.as_ref()),
                (JournalColorStyle::Muted, l_muted.as_ref()),
                (JournalColorStyle::Custom, l_custom.as_ref()),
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
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonApply),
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
                let default_name = tr(MsgId::SettingsThemeCustomJson);
                let name = ct
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or(default_name.as_ref());
                let count = ct.override_count();
                let count_s = count.to_string();
                let label = tr_plural(
                    MsgId::SettingsThemeOverridesBadge,
                    count as u64,
                    &[("name", name), ("n", count_s.as_str())],
                );
                status_badge(label, BadgeTone::Primary, theme)
            }
            None => status_badge(tr(MsgId::SettingsNoCustomOverrides).as_ref(), BadgeTone::Muted, theme),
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
                            .child(tr(MsgId::SettingsThemeJsonOverrides)),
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
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsCopyJson),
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
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsPasteJson),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsImportFileEllipsis),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsExportFileEllipsis),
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
                        zn_ui_theme::tr(zn_i18n::MsgId::CommonClear),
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
                    .child(tr(MsgId::SettingsCustom)),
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
                        tr(MsgId::CommonApply).as_ref(),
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
                .child(zn_ui_theme::tf(
                    MsgId::SettingsAccentLiveHint,
                    &[("scheme", zn_i18n::Arg::Text(active_scheme.label()))],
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
            .h(px(theme.fixed_height(28.)))
            .w(px(210.))
            .items_center()
            .justify_between()
            .gap(px(8.))
            .rounded(px(theme.radius_md))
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
                    .child(snap.font_choice.localized_label()),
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
                .rounded(px(theme.radius_md))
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
                        .rounded(px(theme.radius_md))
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
                                .child(choice.localized_label()),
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
             title: SharedString,
             engine_name: &'static str,
             badge_text: SharedString,
             badge_tone: BadgeTone,
             summary: SharedString,
             active: bool,
             on_select: Box<dyn Fn(&mut Window, &mut App) + 'static>| {
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .rounded(px(theme.radius_md))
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
            .rounded(px(theme.radius_md))
            .cursor_pointer()
            .text_size(px(12. * theme.scale))
            .text_color(theme.muted_foreground)
            .hover(move |s| s.bg(info_hover))
            .on_click(move |_ev, _window, cx| {
                view_info.update(cx, |this, cx| this.toggle_dropdown("cite_engine_info", cx));
            })
            .child(icon("info", 14., theme.muted_foreground))
            .child(if info_open {
                tr(MsgId::SettingsCiteHideDetails)
            } else {
                tr(MsgId::SettingsCiteHowDiffer)
            });

        let (citeproc_card_badge, citeproc_card_tone) = if snap.citeproc_js_installing {
            (tr(MsgId::SettingsStatusDownloading), BadgeTone::Primary)
        } else if snap.disk.citeproc_js_status.installed {
            (tr(MsgId::SettingsCiteSlowerInstalled), BadgeTone::Primary)
        } else if citeproc_js_has_no_download() {
            (tr(MsgId::FirstRunBadgeOptional), BadgeTone::Muted)
        } else {
            (tr(MsgId::SettingsCiteOptionalDownload), BadgeTone::Muted)
        };

        let cards = div()
            .flex()
            .flex_row()
            .gap(px(10.))
            .w_full()
            .child(make_card(
                "settings-cite-engine-citeproc-rs",
                tr(MsgId::StateCiteEngineRecommended),
                "citeproc-rs",
                tr(MsgId::ChromeDefault),
                BadgeTone::Success,
                tr(MsgId::SettingsCiteEngineRsDesc),
                is_citeproc_rs,
                Box::new(move |_window, cx| {
                    state_citeproc_rs.update(cx, |s, cx| {
                        s.set_cite_engine(CiteEngine::CiteprocRs, cx);
                    });
                }),
            ))
            .child(make_card(
                "settings-cite-engine-citeproc",
                tr(MsgId::StateCiteEngineZotero),
                "citeproc-js",
                citeproc_card_badge,
                citeproc_card_tone,
                tr(MsgId::SettingsCiteEngineZoteroDesc),
                is_citeproc,
                Box::new(move |_window, cx| {
                    state_citeproc.update(cx, |s, cx| {
                        s.set_cite_engine(CiteEngine::Citeproc, cx);
                    });
                }),
            ))
            .child(make_card(
                "settings-cite-engine-hayagriva",
                tr(MsgId::StateCiteEngineQuick),
                "Hayagriva",
                tr(MsgId::SettingsCiteEngineBasic),
                BadgeTone::Muted,
                tr(MsgId::SettingsCiteEngineHayagrivaDesc),
                is_hayagriva,
                Box::new(move |_window, cx| {
                    state_hayagriva.update(cx, |s, cx| {
                        s.set_cite_engine(CiteEngine::Hayagriva, cx);
                    });
                }),
            ));

        let citeproc_panel = self.render_citeproc_js_installer_panel(snap, theme);

        let detail = |name: &'static str, plain: SharedString, body: SharedString| {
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
                        .rounded(px(theme.radius_md))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow(theme.raised_shadow())
                        .child(detail(
                            "citeproc-rs",
                            tr(MsgId::StateCiteEngineRecommended),
                            tr(MsgId::SettingsCiteDetailRs),
                        ))
                        .child(detail(
                            "citeproc-js",
                            tr(MsgId::StateCiteEngineZotero),
                            tr(MsgId::SettingsCiteDetailZotero),
                        ))
                        .child(detail(
                            "Hayagriva",
                            tr(MsgId::StateCiteEngineQuick),
                            tr(MsgId::SettingsCiteDetailHayagriva),
                        ))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsCiteFormatterNote)),
                        ),
                )
            })
    }

    fn render_citeproc_js_installer_panel(
        &self,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
    ) -> gpui::Stateful<Div> {
        let status = &snap.disk.citeproc_js_status;
        let busy = snap.citeproc_js_installing;
        let no_download = citeproc_js_has_no_download();
        let (badge_label, badge_tone, summary_line) =
            citeproc_js_status_presentation(status, busy, no_download);

        let mut action_buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.));

        #[cfg(not(target_arch = "wasm32"))]
        {
            if !status.installed && status.source != CiteprocJsSource::EnvDisabled && !no_download {
                let st_dl = self.state.clone();
                let btn_label = if busy {
                    tr(MsgId::SettingsStatusDownloading)
                } else {
                    tr(MsgId::SettingsCiteDownloadCiteprocJs)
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
                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsOpenFolder),
                        Some("folder-open"),
                        ButtonVariant::Outline,
                        26.,
                        theme,
                    )
                    .debug_selector(|| "settings-open-citeproc-js-dir".to_owned())
                    .on_click(move |_ev, _window, cx| {
                        let _ = std::fs::create_dir_all(&folder);
                        let res = open_directory_in_file_manager(&folder);
                        st_open.update(cx, |s, cx| match res {
                            Ok(_) => {}
                            Err(err) => s.toast(
                                tr(MsgId::SettingsCiteOpenVendorErr),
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
                        zn_ui_theme::tr(zn_i18n::MsgId::SecurityRemove),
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
            action_buttons = action_buttons.child(status_badge(zn_ui_theme::tr(zn_i18n::MsgId::SettingsStatusDesktopOnly),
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
            .rounded(px(theme.radius_md))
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
                                        .child(tr(MsgId::SettingsCiteRuntimeTitle)),
                                )
                                .child(status_badge(badge_label, badge_tone, theme))
                                .child(status_badge(
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsBadgeOptionalCpalAgpl),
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
                    .rounded(px(theme.radius_md))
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
                    .rounded(px(theme.radius_md))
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
                            .child(tr_args(MsgId::SettingsCiteDownloadFailed, &[("err", err)])),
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
        let l_installed = tr(MsgId::ChromeInstalled);
        let l_online = tr(MsgId::SettingsCiteTabOnline);
        let mode_toggle = segmented(
            "settings-csl-mode-toggle",
            active_tab,
            &[
                (CslPickerTab::Installed, l_installed.as_ref()),
                (CslPickerTab::Online, l_online.as_ref()),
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
            .h(px(theme.fixed_height(30.)))
            .rounded(px(theme.radius_md))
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
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsBrowseZoteroStyles),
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
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .p(px(4.))
            .pr(px(10.))
            .gap(px(2.));

        // With one field chosen there is nothing left to group by field.
        let group_by = match (snap.style_list_group, snap.style_list_field) {
            (StyleGroupBy::Field, Some(_)) => StyleGroupBy::None,
            (group, _) => group,
        };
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
                let mut filtered: Vec<&CslStyleItem> = query_matched
                    .iter()
                    .copied()
                    .filter(|s| active_cat == "all" || s.category == active_cat)
                    .filter(|s| snap.style_list_field.is_none_or(|f| s.fields.iter().any(|g| g == f)))
                    .collect();
                match snap.style_list_sort {
                    StyleSort::NameAsc => {}
                    StyleSort::NameDesc => filtered.reverse(),
                    StyleSort::Updated => filtered.sort_by(|a, b| b.updated.cmp(&a.updated)),
                }
                // The sort is stable: inside a group the styles keep their order.
                match group_by {
                    StyleGroupBy::None => {}
                    StyleGroupBy::Field => filtered.sort_by(|a, b| cmp_main_field(&a.fields, &b.fields)),
                    StyleGroupBy::Type => filtered.sort_by_key(|s| style_type_rank(&s.category)),
                }
                let group_title = |s: &CslStyleItem| match group_by {
                    StyleGroupBy::None => None,
                    StyleGroupBy::Field => Some(main_field_label(&s.fields)),
                    StyleGroupBy::Type => Some(s.category_label()),
                };

                let mut chips = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.));
                for &(cat_id, cat_label_id) in CSL_CATEGORIES {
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
                    let cat_label = tr(cat_label_id);
                    chips = chips.child(filter_chip(
                        SharedString::from(format!("settings-csl-cat-{cat_id}")),
                        cat_label.as_ref(),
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

                let list_options = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(self.style_field_chip(snap.style_list_field, theme))
                    .child(self.style_group_chip(snap.style_list_group, theme))
                    .child(self.style_sort_chip(snap.style_list_sort, theme));
                let chips = div().flex().flex_col().gap(px(6.)).child(chips).child(list_options);

                let total = filtered.len();
                let summary = if total == all_styles.len() {
                    let count_s = all_styles.len().to_string();
                    tr_args(MsgId::SettingsExtInstalledCount, &[("count", count_s.as_str())])
                        .to_string()
                } else {
                    let shown_s = total.to_string();
                    let total_s = all_styles.len().to_string();
                    tr_args(
                        MsgId::SettingsCiteInstalledOf,
                        &[("shown", shown_s.as_str()), ("total", total_s.as_str())],
                    )
                    .to_string()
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
                                    .child(tr(MsgId::ChromeCiteNoInstalledMatch)),
                            )
                            .child(
                                button(
                                    "settings-csl-empty-try-online",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsSearchZoteroRepo),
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
                        let title = group_title(style);
                        let heading =
                            title.filter(|t| idx == 0 || group_title(filtered[idx - 1]).as_ref() != Some(t));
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
                                badges.child(status_badge(tr(MsgId::SettingsCustom).as_ref(), BadgeTone::Success, theme));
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

                        let row = div()
                                .id(SharedString::from(format!("settings-csl-row-{idx}")))
                                .flex()
                                .flex_row()
                                .flex_none()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .rounded(px(theme.radius_md))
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
                                                        .child(match style.updated.get(..10) {
                                                            Some(date) if snap.style_list_sort == StyleSort::Updated => {
                                                                format!("{} · {date}", style.id)
                                                            }
                                                            _ => style.id.clone(),
                                                        }),
                                                ),
                                        ),
                                )
                                .child(badges);
                        list = list.child(with_group_heading(heading, row, theme));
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
                                .rounded(px(theme.radius_md))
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
                                        .child({
                                            let shown_s = format_number(shown as i64);
                                            let total_s = format_number(total as i64);
                                            tr_args(
                                                MsgId::SettingsCiteShowingShowMore,
                                                &[
                                                    ("shown", shown_s.as_str()),
                                                    ("total", total_s.as_str()),
                                                ],
                                            )
                                        }),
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
                for &(cat_id, cat_label_id) in CSL_CATEGORIES {
                    let is_active = active_cat == cat_id;
                    let view_handle = cx.entity();
                    let cat_label = tr(cat_label_id);
                    chips = chips.child(filter_chip(
                        SharedString::from(format!("settings-csl-online-cat-{cat_id}")),
                        cat_label.as_ref(),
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

                let list_options = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(self.style_field_chip(snap.style_list_field, theme))
                    .child(self.style_group_chip(snap.style_list_group, theme))
                    .child(self.style_sort_chip(snap.style_list_sort, theme));
                let chips = div().flex().flex_col().gap(px(6.)).child(chips).child(list_options);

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
                                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsLoadingZoteroStyles)),
                                ),
                        );
                        tr(MsgId::RelatedLoading).to_string()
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
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsCouldNotReachRepo)),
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
                                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsTryAgain),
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
                        tr(MsgId::StatusOffline).to_string()
                    }
                    RepoIndexState::Loaded(entries) => {
                        let cat_filter = if active_cat == "all" {
                            None
                        } else {
                            Some(active_cat)
                        };
                        let mut matched = zn_cite_runtime::search_repo_styles(
                            entries,
                            &query,
                            cat_filter,
                            usize::MAX,
                        );
                        if let Some(field) = snap.style_list_field {
                            matched.retain(|e| e.fields.iter().any(|f| f == field));
                        }
                        match snap.style_list_sort {
                            // A search has its best matches first.
                            StyleSort::NameAsc if has_query => {}
                            StyleSort::NameAsc => matched.sort_by_cached_key(|e| e.title.to_lowercase()),
                            StyleSort::NameDesc => matched.sort_by_cached_key(|e| {
                                std::cmp::Reverse(e.title.to_lowercase())
                            }),
                            StyleSort::Updated => matched.sort_by(|a, b| b.updated.cmp(&a.updated)),
                        }
                        match group_by {
                            StyleGroupBy::None => {}
                            StyleGroupBy::Field => matched.sort_by(|a, b| cmp_main_field(&a.fields, &b.fields)),
                            StyleGroupBy::Type => matched.sort_by_key(|e| style_type_rank(&e.format)),
                        }
                        let group_title = |e: &zn_ui_state::RepoStyleEntry| match group_by {
                            StyleGroupBy::None => None,
                            StyleGroupBy::Field => Some(main_field_label(&e.fields)),
                            StyleGroupBy::Type => Some(localized_repo_format_label(&e.format)),
                        };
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
                                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsNoRepoStylesMatch)),
                                    ),
                            );
                        } else {
                            let shown = total_matches.min(visible_limit);
                            for (idx, entry) in matched.iter().take(shown).enumerate() {
                                let heading = group_title(entry)
                                    .filter(|t| idx == 0 || group_title(&matched[idx - 1]).as_ref() != Some(t));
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
                                let mut subtitle_parts = Vec::new();
                                if !entry.fields.is_empty() {
                                    subtitle_parts.push(main_field_label(&entry.fields).to_string());
                                }
                                if snap.style_list_sort == StyleSort::Updated {
                                    let date = entry.updated.as_deref().and_then(|d| d.get(..10));
                                    subtitle_parts.extend(date.map(str::to_owned));
                                }
                                let subtitle = subtitle_parts.join(" · ");

                                let right_action = if is_active {
                                    status_badge(tr(MsgId::SettingsStatusInUse).as_ref(), BadgeTone::Success, theme)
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
                                        .child(status_badge(tr(MsgId::ChromeInstalled).as_ref(), BadgeTone::Success, theme))
                                        .child(
                                            button(
                                                SharedString::from(format!(
                                                    "settings-csl-repo-use-{idx}"
                                                )),
                                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsBtnUse),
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
                                            tr(MsgId::FirstRunInstallingEllipsis)
                                        } else {
                                            tr(MsgId::SettingsCiteInstallAndUse)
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

                                let row = div()
                                        .id(SharedString::from(format!(
                                            "settings-csl-repo-row-{idx}"
                                        )))
                                        .flex()
                                        .flex_row()
                                        .flex_none()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(10.))
                                        .rounded(px(theme.radius_md))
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
                                                            localized_repo_format_label(&entry.format),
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
                                        .child(right_action);
                                list = list.child(with_group_heading(heading, row, theme));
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
                                        .rounded(px(theme.radius_md))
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
                                                .child({
                                                    let shown_s = format_number(shown as i64);
                                                    let total_s = format_number(total_matches as i64);
                                                    tr_args(
                                                        MsgId::SettingsCiteShowingShowMore,
                                                        &[
                                                            ("shown", shown_s.as_str()),
                                                            ("total", total_s.as_str()),
                                                        ],
                                                    )
                                                }),
                                        ),
                                );
                            }
                        }

                        if total_matches == total_repo {
                            let count_s = format_number(total_repo as i64);
                            tr_args(
                                MsgId::SettingsCiteStylesOnlineCount,
                                &[("count", count_s.as_str())],
                            )
                            .to_string()
                        } else {
                            let shown_s = format_number(total_matches as i64);
                            let total_s = format_number(total_repo as i64);
                            tr_args(
                                MsgId::SettingsCiteStylesOfTotal,
                                &[("shown", shown_s.as_str()), ("total", total_s.as_str())],
                            )
                            .to_string()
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
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsInstallLocalCslDesktopOnly)),
                )
                .child(status_badge(tr(MsgId::SettingsStatusDesktopOnly).as_ref(), BadgeTone::Muted, theme))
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
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsBrowseCsl),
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
                                        prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::SettingsSelectCslFile)),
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
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsInstallStyle),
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
                        .child({
                            let path_s = styles_dir.display().to_string();
                            tr_args(MsgId::SettingsCitePersonalFolder, &[("path", path_s.as_str())])
                        }),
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
                    .child(tr(MsgId::SettingsCitePreviewAs)),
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
                    .h(px(theme.fixed_height(22.)))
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
        empty_placeholder: impl Into<SharedString>,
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
                .child(empty_placeholder.into());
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
            tr_args(MsgId::SettingsCitePreviewTitle, &[("title", sel.title.as_str())])
        } else {
            tr_args(
                MsgId::SettingsCitePreviewNotInstalled,
                &[("title", sel.title.as_str())],
            )
        };
        let is_installing = self.repo_installing_id.as_deref() == Some(sel.id.as_str());
        let id = sel.id.clone();
        let title = sel.title.clone();
        let installed = sel.installed;

        let action = if sel.installed {
            button(
                "settings-csl-preview-use",
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsUseThisStyle),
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
                    tr(MsgId::FirstRunInstallingEllipsis)
                } else {
                    tr(MsgId::SettingsCiteInstallAndUse)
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
            zn_ui_theme::tr(zn_i18n::MsgId::SettingsBackToCurrentStyle),
            None,
            ButtonVariant::Ghost,
            24.,
            theme,
        )
        .on_click(cx.listener(|this, _ev, _window, cx| {
            this.state.update(cx, |s, cx| s.clear_style_preview(cx));
        }));

        let body: Div = match &sel.status {
            OnlineStylePreviewStatus::Loading => {
                preview_note(tr(MsgId::SettingsCiteLoadingPreview).as_ref(), theme)
            }
            OnlineStylePreviewStatus::Failed(msg) => {
                let retry_id = sel.id.clone();
                let retry_title = sel.title.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .rounded(px(theme.radius_md))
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
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsTryAgain),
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
                .child(Self::preview_texts(out, tr(MsgId::SettingsCiteCitation).as_ref(), theme))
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
            .rounded(px(theme.radius_md))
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
        citation_heading: &str,
        theme: &ThemeTokens,
    ) -> Div {
        let citation_heading = citation_heading.to_owned();
        let citation_empty = out.citation.trim().is_empty();
        let bibliography_entry_count = out
            .bibliography
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count();
        let citation_text = if citation_empty {
            tr(MsgId::SettingsCiteNoInText).to_string()
        } else {
            out.citation.clone()
        };
        let bibliography_heading = if bibliography_entry_count > 1 {
            tr(MsgId::ChromeCiteBibliography)
        } else {
            tr(MsgId::SettingsCiteBibEntry)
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
                        tr(MsgId::ChromeCiteNoBib),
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
                            "numeric" => tr(MsgId::IntStyleNumeric),
                            "note" => tr(MsgId::ListChildNote),
                            _ => tr(MsgId::IntStyleAuthorDate),
                        },
                        match style_category {
                            "numeric" => BadgeTone::Primary,
                            "note" => BadgeTone::Warning,
                            _ => BadgeTone::Muted,
                        },
                        theme,
                    ))
                    .when(updating, |d| {
                        d.child(status_badge(tr(MsgId::SettingsStatusUpdating).as_ref(), BadgeTone::Muted, theme))
                    }),
            )
            .child(
                button(
                    "settings-cite-preview-mode-toggle",
                    if compare_all {
                        tr(MsgId::SettingsCiteComparingAll)
                    } else {
                        tr(MsgId::SettingsCiteCompareAll)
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
            tr(MsgId::SettingsCiteFootnoteCitation)
        } else {
            tr(MsgId::SettingsCiteInTextCitation)
        };

        let body: Div = if compare_all {
            if snap.cite_preview_pending && snap.cite_preview_comparison.is_none() {
                preview_note(tr(MsgId::SettingsCiteFormattingAll).as_ref(), theme)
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
                                citation_heading.as_ref(),
                                js_ms,
                                theme,
                            ))
                            .child(self.render_engine_preview_column(
                                "settings-cite-compare-js",
                                &cmp.citeproc_js,
                                CiteEngine::Citeproc,
                                snap.cite_engine == CiteEngine::Citeproc,
                                citation_heading.as_ref(),
                                js_ms,
                                theme,
                            ))
                            .child(self.render_engine_preview_column(
                                "settings-cite-compare-hayagriva",
                                &cmp.hayagriva,
                                CiteEngine::Hayagriva,
                                snap.cite_engine == CiteEngine::Hayagriva,
                                citation_heading.as_ref(),
                                js_ms,
                                theme,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_state::speed_sample_note()),
                    )
            } else {
                let state_run = self.state.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p(px(10.))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(tr(MsgId::SettingsCiteCompareAllThree)),
                    )
                    .child(
                        button(
                            "settings-cite-run-3way-preview",
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsRunPreview),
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
                CiteEngine::Citeproc => (tr(MsgId::SettingsCiteLiveZotero), BadgeTone::Primary),
                CiteEngine::CiteprocRs => {
                    (tr(MsgId::SettingsCiteLiveRecommended), BadgeTone::Success)
                }
                CiteEngine::Hayagriva => (tr(MsgId::SettingsCiteLiveQuick), BadgeTone::Muted),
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
                    single_header.child(status_badge(tr(MsgId::ChromeCiteFormatting).as_ref(), BadgeTone::Muted, theme));
            }

            let mut single = div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.primary_line)
                .bg(theme.background)
                .p(px(12.))
                .child(single_header);

            match active_out {
                None if snap.cite_preview_pending => {
                    single = single.child(preview_note(tr(MsgId::SettingsCiteFormattingPreview).as_ref(), theme));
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
                            .child(preview_note(tr(MsgId::SettingsCiteNoPreviewYet).as_ref(), theme))
                            .child(
                                button(
                                    "settings-cite-run-single-preview",
                                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsRunPreview),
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
                            .rounded(px(theme.radius_md))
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
                        .child(Self::preview_texts(out, citation_heading.as_ref(), theme))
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
            .rounded(px(theme.radius_md))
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
        citation_heading: &str,
        js_ms: Option<u64>,
        theme: &ThemeTokens,
    ) -> Div {
        let state_use = self.state.clone();
        let (parity_label, parity_tone) = if out.error.is_some() {
            (tr(MsgId::ChromeSyncStateError), BadgeTone::Error)
        } else if out.engine == CiteRuntimeEngine::CiteprocJs {
            (tr(MsgId::SettingsCiteSameAsZotero), BadgeTone::Primary)
        } else {
            match out.matches_js {
                Some(true) => (tr(MsgId::SettingsCiteMatchesZotero), BadgeTone::Success),
                Some(false) => (tr(MsgId::SettingsCiteDiffers), BadgeTone::Warning),
                None => (tr(MsgId::SettingsCiteLive), BadgeTone::Primary),
            }
        };

        let use_btn_id: SharedString = format!("{id}-use").into();

        let mut card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(8.))
            .rounded(px(theme.radius_md))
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
                        status_badge(tr(MsgId::SettingsStatusActive).as_ref(), BadgeTone::Primary, theme).into_any_element()
                    } else {
                        button(use_btn_id, tr(MsgId::SettingsBtnUse).as_ref(), None, ButtonVariant::Outline, 22., theme)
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
                    Some(tr(MsgId::SettingsCiteBaselineNote).to_string())
                }
                (_, Some(js)) => Some(speed_vs_citeproc_js(out.elapsed_ms, js)),
                (_, None) => None,
            };
            let dur_s = format_duration_ms(out.elapsed_ms);
            let mut timing = div().flex().flex_col().gap(px(2.)).child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(tr_args(
                        MsgId::SettingsCiteFormattedIn,
                        &[("time", dur_s.as_str())],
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
                    .rounded(px(theme.radius_md))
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
                                .child(citation_heading.to_owned()),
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
                                .child(tr(MsgId::ChromeCiteBibliography)),
                        )
                        .child(Self::render_bibliography_entries(
                            &out.bibliography,
                            tr(MsgId::SettingsCiteNoBibForStyle),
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
            .h(px(theme.fixed_height(30.)))
            .rounded(px(theme.radius_md))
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
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsOpenShortcutOverlay),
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
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsResetAllShortcuts),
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
                    .child(tr(MsgId::SettingsShortcutsHelpLine)),
            );

        if matched.is_empty() && matched_commands.is_empty() {
            return container.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .rounded(px(theme.radius_md))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.background)
                    .py(px(24.))
                    .child(icon("keyboard", 14., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(tr(MsgId::SettingsShortcutsNoMatch)),
                    ),
            );
        }

        let groups: &[(&str, MsgId)] = &[
            ("Library", MsgId::SidebarLibrary),
            ("Navigation", MsgId::ShortcutGroupNavigation),
            ("Tags 1–9", MsgId::SettingsShortcutsGroupTags),
            ("Reader", MsgId::SettingsSecReader),
            ("Notes", MsgId::A11yNotes),
            ("Window / Layout", MsgId::ShortcutGroupWindow),
        ];

        for &(group_name, group_msg) in groups {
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
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(12.))
                .pb(px(4.))
                .child(group_heading(tr(group_msg).as_ref(), theme));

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
                                .child(Self::fixed_shortcut_label_tr(entry.label)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_none()
                                .items_center()
                                .gap(px(10.))
                                .child(kbd_chord(&zn_ui_state::platform_keys(entry.keys), theme))
                                .child(
                                    div()
                                        .w(px(56.))
                                        .text_size(px(11. * theme.scale))
                                        .text_color(theme.muted_foreground)
                                        .child(tr(MsgId::SettingsShortcutsFixed)),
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

    fn fixed_shortcut_label_tr(label: &'static str) -> SharedString {
        match label {
            "Open item PDF or primary attachment" => tr(MsgId::SettingsFixedScOpenPdf),
            "Move selected items to Trash" => tr(MsgId::ChromeShortcutsMoveTrash),
            "Mark selected items read or unread" => tr(MsgId::SettingsFixedScReadUnread),
            "Move through items or sidebar rows" => tr(MsgId::SettingsFixedScMoveRows),
            "Extend item selection" => tr(MsgId::SettingsFixedScExtendSel),
            "Collapse / expand attachments or collection" => tr(MsgId::SettingsFixedScToggleExpand),
            "Open / close all attachments or collections" => {
                tr(MsgId::SettingsFixedScToggleExpandAll)
            }
            "Jump to first / last row" => tr(MsgId::SettingsFixedScJumpFirstLast),
            "Rename the selected collection or saved search" => tr(MsgId::SettingsFixedScRenameColl),
            "Go to tab 1–9 (9 is the last tab)" => tr(MsgId::SettingsFixedScGotoTab),
            "Search open and recently closed tabs" => tr(MsgId::SettingsFixedScSearchTabs),
            "Toggle coloured tag at position 1–9" => tr(MsgId::SettingsFixedScToggleTag),
            "Clear active search or tag filter" => tr(MsgId::SettingsFixedScClearSearch),
            "Zoom PDF in / out" => tr(MsgId::SettingsFixedScZoomPdf),
            "Fit PDF to page width" => tr(MsgId::SettingsFixedScFitWidth),
            "Scroll the document by most of a screen" => tr(MsgId::SettingsFixedScScrollScreen),
            "Bold / italic in note editor" => tr(MsgId::SettingsFixedScBoldItalic),
            "Undo / redo" => tr(MsgId::SettingsFixedScUndoRedo),
            "Reopen the last closed tab" => tr(MsgId::SettingsFixedScReopenTab),
            "Open a new window" => tr(MsgId::SettingsFixedScNewWindow),
            "Hide Zinc / hide the other apps" => tr(MsgId::SettingsFixedScHideApps),
            "Hide Zinc" => tr(MsgId::MenuHideZinc),
            "Minimize the window" => tr(MsgId::SettingsFixedScMinimize),
            _ => SharedString::new_static(label),
        }
    }

    fn shortcut_command_label_tr(id: &str, fallback: &'static str) -> SharedString {
    match id {
        "library.select_all" => tr(MsgId::ShortcutSelectAll),
        "library.copy_citation" => tr(MsgId::ShortcutCopyCitation),
        "library.copy_bibliography" => tr(MsgId::ShortcutCopyBibliography),
        "library.advanced_search" => tr(MsgId::ShortcutAdvancedSearch),
        "library.focus_search" => tr(MsgId::ShortcutFocusSearch),
        "library.new_item" => tr(MsgId::ShortcutNewItem),
        "library.add_by_identifier" => tr(MsgId::ShortcutAddByIdentifier),
        "library.new_note" => tr(MsgId::ShortcutNewNote),
        "library.import" => tr(MsgId::ShortcutImportFiles),
        "library.import_clipboard" => tr(MsgId::ShortcutImportClipboard),
        "tabs.next" => tr(MsgId::ShortcutNextTab),
        "tabs.previous" => tr(MsgId::ShortcutPrevTab),
        "tabs.new" => tr(MsgId::ShortcutNewTab),
        "tabs.close" => tr(MsgId::ShortcutCloseTab),
        "app.settings" => tr(MsgId::ShortcutOpenSettings),
        "app.shortcut_help" => tr(MsgId::ShortcutShowHelp),
        "nav.next_pane" => tr(MsgId::ShortcutNextPane),
        "nav.previous_pane" => tr(MsgId::ShortcutPrevPane),
        "app.focus_sidebar" => tr(MsgId::ShortcutFocusSidebar),
        "reader.find" => tr(MsgId::ShortcutReaderFind),
        "reader.read_aloud" => tr(MsgId::ShortcutReadAloud),
        "reader.read_aloud_next" => tr(MsgId::ShortcutReadAloudNext),
        "reader.read_aloud_previous" => tr(MsgId::ShortcutReadAloudPrev),
        "reader.read_aloud_next_paragraph" => tr(MsgId::ShortcutReadAloudNextPara),
        "reader.read_aloud_previous_paragraph" => tr(MsgId::ShortcutReadAloudPrevPara),
        "app.toggle_sidebar" => tr(MsgId::ShortcutToggleSidebar),
        "app.toggle_item_pane" => tr(MsgId::ShortcutToggleItemPane),
        "app.toggle_menubar" => tr(MsgId::ShortcutToggleMenubar),
        "app.layout_edit" => tr(MsgId::ShortcutLayoutEdit),
        "layout.undo" => tr(MsgId::ShortcutLayoutUndo),
        "app.sync_now" => tr(MsgId::ShortcutSyncNow),
        "app.sync_status" => tr(MsgId::ShortcutSyncStatus),
        "app.quit" => tr(MsgId::ShortcutQuit),
        _ => SharedString::from(fallback),
    }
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
                .h(px(theme.fixed_height(22.)))
                .px(px(8.))
                .rounded(px(theme.radius_sm))
                .border_1()
                .border_color(theme.primary)
                .bg(with_alpha(theme.primary, 0.08))
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.primary)
                .child(tr(MsgId::SettingsShortcutsPressKeys))
                .into_any_element()
        } else if display == "Not set" {
            div()
                .text_size(px(11.5 * theme.scale))
                .text_color(theme.muted_foreground)
                .child(tr(MsgId::SettingsShortcutsNone))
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
                zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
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
                zn_ui_theme::tr(zn_i18n::MsgId::SettingsChangeBtn),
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
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonReset),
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
                        .child(Self::shortcut_command_label_tr(def.id, def.label)),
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
                    .rounded(px(theme.radius_md))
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
                    ShortcutNotice::InUse { chord, other } => {
                        let keys_s = chord.display();
                        let other_s = Self::shortcut_command_label_tr(other.id, other.label);
                        boxed
                        .child(text(
                            tr_args(
                                MsgId::SettingsShortcutsConflictDetail,
                                &[("keys", keys_s.as_str()), ("other", other_s.as_ref())],
                            )
                            .to_string(),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.))
                                .child(
                                    button(
                                        SharedString::from(format!("shortcut-replace-{id}")),
                                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsUseKeysHere),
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
                                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsKeepOldShortcut),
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
                        )
                    }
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
                    .rounded(px(theme.radius_md))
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
                                        zn_ui_theme::tr(zn_i18n::MsgId::SettingsPluginsEmpty),
                                    ),
                            ),
                    ),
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
                title_row = title_row.child(status_badge(tr(MsgId::SettingsStatusVerified).as_ref(), BadgeTone::Primary, theme));
            }
            if let Some(entry) = blocked {
                let (label, tone) = if entry.hard {
                    (tr(MsgId::SettingsPluginBadgeBlocked), BadgeTone::Error)
                } else {
                    (tr(MsgId::SettingsPluginBadgeWarning), BadgeTone::Warning)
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
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginConfirmUninstall),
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
                                    s.uninstall_plugin_async(&target_id, cx);
                                });
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        button(
                            ("settings-plugin-cancel-uninstall", idx),
                            zn_ui_theme::tr(zn_i18n::MsgId::SecurityCancel),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginUninstall),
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
                                    s.toggle_plugin_enabled_async(&pid, cx);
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
                .rounded(px(theme.radius_md))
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
                    .rounded(px(theme.radius_md))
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
                            zn_ui_theme::tr(zn_i18n::MsgId::ItemPaneTabDetails),
                            Some("external-link"),
                            ButtonVariant::Ghost,
                            22.,
                            theme,
                        )
                        .on_click(move |_ev, _window, cx| {
                            if let Err(err) = open_external_url(&url_owned, cx) {
                                state_for_url.update(cx, |s, cx| {
                                    s.toast(
                                        tr(MsgId::SettingsPluginOpenAdvisoryErr),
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

    fn render_search_by_meaning(
        &self,
        meta: &'static SettingMeta,
        snap: &SettingsSnapshot,
        theme: &ThemeTokens,
    ) -> Div {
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
            .h(px(theme.fixed_height(28.)))
            .items_center()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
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
                        tr(MsgId::SettingsSemanticRebuilding)
                    } else {
                        tr(MsgId::SettingsSemanticRebuildIndex)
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
            .rounded(px(theme.radius_md))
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
                    .child(stat_pill(tr(MsgId::SettingsLabelModel).as_ref(), model_label.to_owned()))
                    .child(stat_pill(tr(MsgId::SettingsLabelEngine).as_ref(), backend_value))
                    .child(stat_pill(
                        tr(MsgId::SettingsSemanticIndexedItems).as_ref(),
                        format_number(snap.semantic_indexed_items as i64),
                    ))
                    .child(stat_pill(
                        tr(MsgId::SettingsSemanticTotalChunks).as_ref(),
                        format_number(snap.semantic_indexed_chunks as i64),
                    ))
                    .child(stat_pill(tr(MsgId::SettingsLabelIndexSize).as_ref(), size_label)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(
                        snap.semantic_local_model_compiled && !snap.semantic_model_downloaded,
                        |d| {
                            let downloading = snap.semantic_model_downloading;
                            let dl_hover = with_alpha(theme.primary, 0.14);
                            let mut btn = div()
                                .id("settings-semantic-download-btn")
                                .debug_selector(|| "settings-semantic-download-btn".into())
                                .flex()
                                .flex_none()
                                .h(px(theme.fixed_height(28.)))
                                .items_center()
                                .gap(px(6.))
                                .rounded(px(theme.radius_md))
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
                                            tr(MsgId::SettingsStatusDownloading)
                                        } else if snap.semantic_legacy_model_needs_redownload {
                                            tr(MsgId::SettingsSemanticDownloadUpdate)
                                        } else {
                                            tr(MsgId::SettingsSemanticDownloadModel)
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
                                            s.download_bekko_model(cx);
                                        });
                                    });
                            }
                            d.child(btn)
                        },
                    )
                    .child(rebuild_btn),
            );

        div()
            .debug_selector(|| "settings-search-by-meaning".into())
            .w_full()
            .flex()
            .flex_col()
            .pb(px(4.))
            .child(setting_row(
                localized_setting_label(meta).as_ref(),
                localized_setting_description(meta).as_deref(),
                false,
                enable_ctrl,
                theme,
            ))
            .child(setting_row(
                tr(MsgId::SettingsSemanticIncludePdfTitle).as_ref(),
                Some(tr(MsgId::SettingsSemanticIncludePdfDesc).as_ref()),
                false,
                pdf_ctrl,
                theme,
            ))
            .when(
                snap.semantic_legacy_model_needs_redownload && !snap.semantic_model_downloaded,
                |card| {
                    card.child(
                        div()
                            .id("settings-semantic-legacy-notice")
                            .debug_selector(|| "settings-semantic-legacy-notice".into())
                            .mt(px(10.))
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(px(theme.radius_md))
                            .border_1()
                            .border_color(theme.primary_line)
                            .bg(theme.primary_soft)
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsModelUpdateNeededTitle)),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsModelUpdateNeededBody)),
                            ),
                    )
                },
            )
            .child(stats_bar)
    }

    fn render_local_services_card(&self, snap: &SettingsSnapshot, theme: &ThemeTokens) -> Div {
        let svc = &snap.service_status;
        let (connector_desc, connector_badge, connector_tone) = if cfg!(target_arch = "wasm32") {
            (
                tr(MsgId::SettingsSvcBrowserDesktopOnly).to_string(),
                tr(MsgId::SettingsStatusDesktopOnly).to_string(),
                BadgeTone::Muted,
            )
        } else {
            crate::zotero_port_section::connector_service_row_summary(svc)
        };
        let (wp_desc, wp_badge, wp_tone) = if cfg!(target_arch = "wasm32") {
            (
                tr(MsgId::SettingsSvcWordDesktopOnly).to_string(),
                tr(MsgId::SettingsStatusDesktopOnly).to_string(),
                BadgeTone::Muted,
            )
        } else {
            crate::zotero_port_section::word_processor_service_row_summary(svc)
        };

        let trans_count_s = format_number(svc.translator_count as i64);
        let rows: Vec<(SharedString, String, String, BadgeTone)> = vec![
            (
                tr(MsgId::SettingsSvcBrowserPortTitle),
                connector_desc,
                connector_badge,
                connector_tone,
            ),
            (
                tr(MsgId::SettingsSvcWordPortTitle),
                wp_desc,
                wp_badge,
                wp_tone,
            ),
            (
                tr(MsgId::SettingsSvcOtherAiAppsTitle),
                tr(MsgId::SettingsSvcMcpDesc).to_string(),
                if cfg!(target_arch = "wasm32") {
                    tr(MsgId::SettingsStatusDesktopOnly).to_string()
                } else if !snap.other_ai_apps {
                    tr(MsgId::CommonOff).to_string()
                } else if svc.mcp_enabled {
                    tr(MsgId::SettingsStatusRunning).to_string()
                } else {
                    tr(MsgId::SettingsStatusAvailable).to_string()
                },
                if cfg!(target_arch = "wasm32") || !snap.other_ai_apps {
                    BadgeTone::Muted
                } else if svc.mcp_enabled {
                    BadgeTone::Success
                } else {
                    BadgeTone::Primary
                },
            ),
            (
                tr(MsgId::SettingsSvcSiteImportersTitle),
                tr(MsgId::SettingsSvcSiteImportersDesc).to_string(),
                tr_args(
                    MsgId::SettingsSvcCountAvailable,
                    &[("count", trans_count_s.as_str())],
                )
                .to_string(),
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
                    tr(MsgId::SettingsCapCitationFormatter),
                    tr(MsgId::SettingsSvcCiteFormatterDesc).to_string(),
                    cite_badge,
                    cite_tone,
                )
            },
            (
                tr(MsgId::SettingsSvcPluginSandboxTitle),
                tr(MsgId::SettingsSvcPluginSandboxDesc).to_string(),
                if svc.wasmtime_ready {
                    tr(MsgId::ChromeAddIdReady).to_string()
                } else {
                    tr(MsgId::SettingsSvcStandby).to_string()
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
                    .rounded(px(theme.radius_md))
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
        let port_s = port.to_string();
        let (chrome_badge, chrome_tone, chrome_desc) = if cfg!(target_arch = "wasm32") {
            (
                tr(MsgId::SettingsStatusDesktopOnly),
                BadgeTone::Muted,
                tr(MsgId::SettingsIntBrowserDesktopDesc).to_string(),
            )
        } else if chrome_installed {
            (
                tr(MsgId::ChromeInstalled),
                BadgeTone::Success,
                if running {
                    tr_args(
                        MsgId::SettingsIntNativeHostPort,
                        &[("port", port_s.as_str())],
                    )
                    .to_string()
                } else {
                    tr(MsgId::SettingsIntNativeHostClosed).to_string()
                },
            )
        } else if !snap.integrations_loaded {
            (
                tr(MsgId::SettingsStatusChecking),
                BadgeTone::Muted,
                tr(MsgId::SettingsIntCheckingConnector).to_string(),
            )
        } else if cfg!(target_os = "windows") {
            (
                tr(MsgId::SettingsStatusNotInstalled),
                BadgeTone::Warning,
                tr(MsgId::SettingsIntConnectorDesc).to_string(),
            )
        } else {
            (
                tr(MsgId::SettingsStatusNotInstalled),
                BadgeTone::Warning,
                tr(MsgId::SettingsIntConnectorUnregisteredDesc).to_string(),
            )
        };

        let (official_zotero_badge, official_zotero_tone, official_zotero_desc) =
            if cfg!(target_arch = "wasm32") {
                (
                    tr(MsgId::SettingsStatusDesktopOnly).to_string(),
                    BadgeTone::Muted,
                    tr(MsgId::SettingsIntZoteroDesktopDesc).to_string(),
                )
            } else {
                let (_, badge, tone) =
                    crate::zotero_port_section::connector_service_row_summary(&snap.service_status);
                let desc = if running {
                    tr_args(
                        MsgId::SettingsIntZoteroPortWorks,
                        &[("port", port_s.as_str())],
                    )
                    .to_string()
                } else {
                    tr(MsgId::SettingsIntZoteroEnablePort).to_string()
                };
                (badge, tone, desc)
            };

        let word_installed = int_status.word.installed;
        let word_available = int_status.word.available;
        let word_running = int_status.word.word_running;
        let (word_badge, word_tone, word_desc) = if cfg!(target_arch = "wasm32") {
            (
                tr(MsgId::SettingsStatusDesktopOnly),
                BadgeTone::Muted,
                tr(MsgId::SettingsIntWordDesktopDesc).to_string(),
            )
        } else if cfg!(target_os = "windows") {
            if !snap.integrations_loaded {
                (
                    tr(MsgId::SettingsStatusChecking),
                    BadgeTone::Muted,
                    tr(MsgId::SettingsIntCheckingWord).to_string(),
                )
            } else if word_installed {
                (
                    tr(MsgId::ChromeInstalled),
                    BadgeTone::Success,
                    if word_running {
                        tr(MsgId::SettingsIntWordCloseReinstall).to_string()
                    } else {
                        tr(MsgId::SettingsIntWordInstalledRibbon).to_string()
                    },
                )
            } else if word_running {
                (
                    tr(MsgId::SettingsStatusNotInstalled),
                    BadgeTone::Warning,
                    tr(MsgId::SettingsIntWordCloseFirst).to_string(),
                )
            } else {
                (
                    tr(MsgId::SettingsStatusNotInstalled),
                    BadgeTone::Warning,
                    tr(MsgId::SettingsIntWordNotInstalledDesc).to_string(),
                )
            }
        } else {
            let (wp_label, wp_tone) = crate::zotero_port_section::word_processor_integration_badge(
                snap.service_status.word_processor_port_state,
            );
            (
                wp_label,
                wp_tone,
                tr(MsgId::SettingsIntWordOtherOsDesc).to_string(),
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
                    tr(MsgId::FirstRunInstallingEllipsis)
                } else {
                    tr(MsgId::ChromeNoticeInstallConnector)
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
                let reinstall_label = if busy_chrome {
                    tr(MsgId::ReaderWorking)
                } else {
                    tr(MsgId::CommonReinstall)
                };
                let uninstall_label = if busy_chrome {
                    tr(MsgId::ReaderWorking)
                } else {
                    tr(MsgId::ChromePluginUninstall)
                };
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
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsGetZincExtension),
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
                    this.state.update(cx, |s, cx| s.get_browser_extension(cx));
                })),
            )
            .child(
                button(
                    "settings-connector-refresh",
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonRefresh),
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
            .rounded(px(theme.radius_md))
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
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsZincBrowserConnector)),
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
            .child(browser_actions)
            .when(!cfg!(target_arch = "wasm32"), |card| {
                card.child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(AppState::browser_extension_steps()),
                )
            });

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
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsZoteroConnectorPage),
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
                    zn_ui_theme::tr(zn_i18n::MsgId::SettingsCopyConnectionAddress),
                    Some("copy"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .on_click(cx.listener(move |_this, _ev, _window, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        connector_url_copy.clone(),
                    ));
                })),
            );
        }

        let official_zotero_card = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(theme.radius_md))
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
                                    .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsOfficialZoteroConnector)),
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
            .rounded(px(theme.radius_md))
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
                                        tr(MsgId::SettingsIntWordAddinTitle)
                                    } else {
                                        tr(MsgId::SettingsIntWordIntegrationTitle)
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
                    tr(MsgId::FirstRunInstallingEllipsis)
                } else {
                    tr(MsgId::SettingsIntInstallWordBtn)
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
                let reinstall_label = if busy_word {
                    tr(MsgId::ReaderWorking)
                } else {
                    tr(MsgId::CommonReinstall)
                };
                let uninstall_label = if busy_word {
                    tr(MsgId::ReaderWorking)
                } else {
                    tr(MsgId::ChromePluginUninstall)
                };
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
                    zn_ui_theme::tr(zn_i18n::MsgId::CommonRefresh),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::SettingsLibreOfficeGuide),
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
                                        tr(MsgId::SettingsIntOpenGuideErr),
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
            .rounded(px(theme.radius_md))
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::SettingsNotifyMissingConnectors)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(
                                zn_ui_theme::tr(zn_i18n::MsgId::SettingsConnectorsReminderDesc),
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
        for &(name_id, summary_id) in BUILT_IN_CAPABILITIES {
            let name = tr(name_id);
            let summary = tr(summary_id);
            grid = grid.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .rounded(px(theme.radius_md))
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
                    .child(status_badge(tr(MsgId::SettingsStatusActive).as_ref(), BadgeTone::Success, theme)),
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
                                .child(zn_ui_theme::localized_item_type_label("journalArticle")),
                        )
                        .child(
                            div()
                                .font_family(theme.font_title.clone())
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(tr(MsgId::SetRowAppearanceItemHeaderLbl)),
                        ),
                )
                .child(
                    div()
                        .font_family(theme.font_sans.clone())
                        .text_size(px(10.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(tr(MsgId::SettingsPreviewLabel)),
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
                        .child(zn_ui_theme::tp(
                            MsgId::SettingsPreviewItemCount,
                            3,
                            &[("count", zn_i18n::Arg::Int(3))],
                        )),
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
                            .child(tr(MsgId::SettingsPreviewSampleTitle)),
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
            let (fields, updated) = csl_info(&xml);
            styles.push(CslStyleItem {
                fields,
                updated,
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
        Err(tr(MsgId::SettingsCslErrBrowser).to_string())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !path.exists() {
            let path_s = path.display().to_string();
            return Err(
                tr_args(MsgId::SettingsCslErrNotFound, &[("path", path_s.as_str())]).to_string(),
            );
        }
        if !path.is_file() {
            let path_s = path.display().to_string();
            return Err(
                tr_args(MsgId::SettingsCslErrNotFile, &[("path", path_s.as_str())]).to_string(),
            );
        }
        let xml = fs::read_to_string(path).map_err(|e| {
            let path_s = path.display().to_string();
            let err_s = e.to_string();
            tr_args(
                MsgId::SettingsCslErrRead,
                &[("path", path_s.as_str()), ("err", err_s.as_str())],
            )
            .to_string()
        })?;
        let trimmed = xml.trim();
        if !trimmed.contains("<style") || !trimmed.contains("</style>") {
            return Err(tr(MsgId::SettingsCslErrInvalid).to_string());
        }
        if !trimmed.contains("<info") && !trimmed.contains("<citation") {
            return Err(tr(MsgId::SettingsCslErrMissingMeta).to_string());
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
            return Err(tr(MsgId::SettingsCslErrNoId).to_string());
        }
        let title =
            extract_xml_tag_in_info(&xml, "title").unwrap_or_else(|| fallback_stem.to_owned());
        let category = extract_csl_category(&xml);

        fs::create_dir_all(target_dir).map_err(|e| {
            let path_s = target_dir.display().to_string();
            let err_s = e.to_string();
            tr_args(
                MsgId::SettingsCslErrCreateDir,
                &[("path", path_s.as_str()), ("err", err_s.as_str())],
            )
            .to_string()
        })?;
        let dest = target_dir.join(format!("{slug}.csl"));
        fs::write(&dest, &xml).map_err(|e| {
            let path_s = dest.display().to_string();
            let err_s = e.to_string();
            tr_args(
                MsgId::SettingsCslErrWrite,
                &[("path", path_s.as_str()), ("err", err_s.as_str())],
            )
            .to_string()
        })?;

        let (fields, updated) = csl_info(&xml);
        Ok(CslStyleItem {
            fields,
            updated,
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

/// The group a style is listed under when styles are grouped by field of study.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum MainField<'a> {
    /// For any field, or for more than three (APA, Chicago).
    General,
    Named(&'a str),
    Unknown,
}

fn main_field(fields: &[String]) -> MainField<'_> {
    match fields {
        [] => MainField::Unknown,
        fields if fields.len() > 3 => MainField::General,
        fields => fields
            .iter()
            .find(|f| *f != "generic-base")
            .map_or(MainField::General, |f| MainField::Named(f)),
    }
}

fn main_field_label(fields: &[String]) -> SharedString {
    match main_field(fields) {
        MainField::General => tr(MsgId::SettingsSecGeneral),
        MainField::Named(field) => format_repo_field(field).into(),
        MainField::Unknown => tr(MsgId::ListGroupOther),
    }
}

fn cmp_main_field(a: &[String], b: &[String]) -> std::cmp::Ordering {
    main_field(a).cmp(&main_field(b))
}

fn style_type_rank(category: &str) -> u8 {
    match category {
        "author-date" => 0,
        "numeric" => 1,
        "note" => 2,
        "author" => 3,
        _ => 4,
    }
}

/// The heading of a group is part of its first row: the place of a row in the list stays its
/// number, which the arrow keys scroll to.
fn with_group_heading(
    heading: Option<SharedString>,
    row: gpui::Stateful<Div>,
    theme: &ThemeTokens,
) -> gpui::AnyElement {
    match heading {
        Some(title) => div()
            .flex()
            .flex_col()
            .flex_none()
            .child(group_heading(&title, theme).px(px(10.)).pb(px(4.)))
            .child(row)
            .into_any_element(),
        None => row.into_any_element(),
    }
}

/// The fields of study and the date of the last change that a style names in its `<info>`.
fn csl_info(xml: &str) -> (Vec<String>, String) {
    let info = xml.split_once("</info>").map_or("", |(info, _)| info);
    let fields = info
        .split("<category")
        .skip(1)
        .filter_map(|c| c.split_once('>')?.0.split_once("field=\"")?.1.split_once('"'))
        .map(|(field, _)| field.to_owned())
        .collect();
    (fields, extract_xml_tag_in_info(xml, "updated").unwrap_or_default())
}

/// [`csl_info`] of every style in [`BUILTIN_CSL_CATALOG`], read once.
static BUILTIN_CSL_INFO: std::sync::LazyLock<Vec<(Vec<String>, String)>> =
    std::sync::LazyLock::new(|| {
        BUILTIN_CSL_CATALOG
            .iter()
            .map(|(id, ..)| {
                zn_cite_runtime::resolve_style_xml(id).map(|xml| csl_info(&xml)).unwrap_or_default()
            })
            .collect()
    });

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
            update_channel: UpdateChannel::Beta,
            auto_update_check: false,
            auto_update_download: true,
        };
        let parsed = ExtraSettings::parse(&orig.serialize());
        assert_eq!(parsed, orig);

        assert_eq!(user_data_dir(), zn_ui_theme::platform::app_config_dir());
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
        let (lbl, tone, summary) = citeproc_js_status_presentation(&missing, false, false);
        assert_eq!(lbl, "Not installed");
        assert!(matches!(tone, BadgeTone::Muted));
        assert!(summary.contains("3 MB"));
        let (_, _, unavailable) = citeproc_js_status_presentation(&missing, false, true);
        assert_eq!(
            unavailable,
            "There is no download for this type of computer yet. Zinc uses its built-in formatter."
        );

        let (busy_lbl, busy_tone, busy_summary) =
            citeproc_js_status_presentation(&missing, true, false);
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
        let (ok_lbl, ok_tone, ok_summary) =
            citeproc_js_status_presentation(&installed, false, false);
        assert_eq!(ok_lbl, "Installed · 2.4.63");
        assert!(matches!(ok_tone, BadgeTone::Success));
        assert!(ok_summary.contains("no restart"));

        let env_over = CiteprocJsStatus {
            installed: true,
            source: CiteprocJsSource::EnvOverride,
            is_user_managed: false,
            ..installed.clone()
        };
        let (env_lbl, _, env_summary) = citeproc_js_status_presentation(&env_over, false, false);
        assert_eq!(env_lbl, "Custom (ZN_CITEPROC_WORKER)");
        assert!(env_summary.contains("ZN_CITEPROC_WORKER"));

        let disabled = CiteprocJsStatus {
            installed: false,
            source: CiteprocJsSource::EnvDisabled,
            ..CiteprocJsStatus::default()
        };
        let (dis_lbl, _, dis_summary) =
            citeproc_js_status_presentation(&disabled, false, false);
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
            Some((SharedString::from("Word (Office.js)"), BadgeTone::Muted))
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Linux, true, false),
            Some((SharedString::from("Word Unavailable"), BadgeTone::Muted))
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Windows, false, false),
            Some((SharedString::from("Word Checking…"), BadgeTone::Muted))
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Windows, true, false),
            Some((SharedString::from("Word Not Installed"), BadgeTone::Warning))
        );
        assert_eq!(
            word_addin_status_badge(SettingsPlatform::Windows, true, true),
            Some((SharedString::from("Word Ready"), BadgeTone::Success))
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
) -> Option<(SharedString, BadgeTone)> {
    match platform {
        SettingsPlatform::Wasm => None,
        SettingsPlatform::Windows => {
            if !integrations_loaded {
                Some((tr(MsgId::SettingsWordBadgeChecking), BadgeTone::Muted))
            } else if word_installed {
                Some((tr(MsgId::SettingsWordBadgeReady), BadgeTone::Success))
            } else {
                Some((tr(MsgId::SettingsWordBadgeNotInstalled), BadgeTone::Warning))
            }
        }
        SettingsPlatform::MacOs => Some((tr(MsgId::SettingsWordBadgeOfficeJs), BadgeTone::Muted)),
        SettingsPlatform::Linux => Some((tr(MsgId::SettingsWordBadgeUnavailable), BadgeTone::Muted)),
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
        CiteEngine::Citeproc if citeproc_js_ready => (
            tr(MsgId::SettingsCiteBadgeReadyJs).to_string(),
            BadgeTone::Success,
        ),
        CiteEngine::Citeproc | CiteEngine::CiteprocRs => (
            tr(MsgId::SettingsCiteBadgeReadyRs).to_string(),
            BadgeTone::Success,
        ),
        CiteEngine::Hayagriva => (
            tr(MsgId::SettingsCiteBadgeReadyHayagriva).to_string(),
            BadgeTone::Success,
        ),
    }
}

/// True on a desktop computer that has no citeproc-js download. The browser build says
/// "Desktop only" instead.
fn citeproc_js_has_no_download() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        !zn_cite_runtime::citeproc_install::citeproc_js_download_available()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

fn citeproc_js_status_presentation(
    status: &CiteprocJsStatus,
    installing: bool,
    no_download: bool,
) -> (String, BadgeTone, String) {
    if installing {
        return (
            tr(MsgId::SettingsStatusDownloading).to_string(),
            BadgeTone::Primary,
            tr_args(
                MsgId::SettingsCiteDownloadingWorker,
                &[("version", zn_cite_runtime::CITEPROC_JS_VERSION)],
            )
            .to_string(),
        );
    }

    match status.source {
        CiteprocJsSource::UserVendor => {
            let label = match status.version.as_deref().filter(|v| !v.is_empty()) {
                Some(v) => tr_args(MsgId::SettingsCiteInstalledVer, &[("version", v)]).to_string(),
                None => tr(MsgId::ChromeInstalled).to_string(),
            };
            (
                label,
                BadgeTone::Success,
                tr(MsgId::SettingsCiteInstalledVendorDesc).to_string(),
            )
        }
        CiteprocJsSource::EnvOverride => (
            tr(MsgId::SettingsCiteCustomEnv).to_string(),
            BadgeTone::Success,
            tr(MsgId::SettingsCiteCustomEnvDesc).to_string(),
        ),
        CiteprocJsSource::External => (
            tr(MsgId::ChromeInstalled).to_string(),
            BadgeTone::Success,
            tr(MsgId::SettingsCiteExternalVendorDesc).to_string(),
        ),
        CiteprocJsSource::EnvDisabled => (
            tr(MsgId::SettingsCiteDisabledEnv).to_string(),
            BadgeTone::Muted,
            tr(MsgId::SettingsCiteDisabledEnvDesc).to_string(),
        ),
        CiteprocJsSource::NotInstalled => (
            tr(MsgId::SettingsStatusNotInstalled).to_string(),
            BadgeTone::Muted,
            if no_download {
                tr(MsgId::SettingsCiteNoDownloadArch).to_string()
            } else {
                tr(MsgId::SettingsCiteNotBundledDesc).to_string()
            },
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
fn preview_note(text: &str, theme: &ThemeTokens) -> Div {
    div()
        .text_size(px(12. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(text.to_owned())
}
