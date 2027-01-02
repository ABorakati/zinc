pub mod attachment_kind;
pub mod backend;
pub mod collection_style;
pub mod demo;
#[cfg(not(target_arch = "wasm32"))]
pub mod first_picture;
pub mod item_menu;
pub mod item_sections;
pub mod sidebar_sections;
pub mod locate;
pub mod menu_layout;
pub mod power;
pub mod read_aloud;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod saved_search_full;
pub mod shortcuts;
pub mod types;
pub mod undo;
pub mod window_frame;

pub use zn_engine_ctl::integrations::{ConnectorSetupNotice, IntegrationsStatus};
pub use zn_services::{WatchedFileAction, WatchedFolderConfig, WatchedFoldersSettings};
pub use zn_engine_ctl::zotero_compat::ZoteroPortState;
pub use zn_base::traits::SqlBackend;
pub use backend::cite_search::{CiteMatch, CiteQuery, CiteSearch};
#[cfg(not(target_arch = "wasm32"))]
pub use backend::{LibraryCopyRow, size_in_mb};
pub use backend::{ChatInfo, ChatPlace, Chats, OpenReaderPageRegistry, ReaderPageSuggestion};
#[cfg(target_arch = "wasm32")]
pub use backend::register_web_add_by_identifier_hook;
#[cfg(target_arch = "wasm32")]
pub use backend::{register_web_retrieve_metadata_from_child_hook, register_web_retrieve_metadata_hook};
pub use backend::{
    WATCHED_ACTIVITY_LIMIT, WatchedImportActivity, WatchedImportStatus, abbreviate_folder_path,
};
pub use backend::whats_new::{
    MAX_RECENT_RELEASES, RELEASE_PICTURES, ReleaseNoteGroup, ReleaseNoteItem,
    ReleaseNotePicture, ReleaseNotesEntry, ReleasePictureFile,
    current_installed_release_version, normalize_release_version, parse_changelog_releases,
    recent_release_notes, should_show_whats_new_after_update,
};
pub use attachment_kind::{
    AttachmentKind, classify_attachment, image_mime_for, plugin_document_format, reader_type_label,
};
pub use backend::add_items_full::{
    AddItemChoice, AddItemsDialog, AddItemsPrompt, ChoosePrompt, CreateParentPrompt,
    DuplicateChoice, DuplicatePrompt, ExistingMatch, TranslatorAttachment,
};
pub use backend::copy_to_library::{CopyDifference, CopyExistsPrompt, CopyPlace, CopySide, CopyToPrompt};
pub use zn_connector::additems::copy_to_library::existing::{Keep, PartKind};
pub use zn_connector::additems::copy_to_library::{CopyOptions, CopyTarget};
#[cfg(not(target_arch = "wasm32"))]
pub use backend::attachment_files::{
    AttachmentFilesJob, AttachmentFilesOutcome, PaperNames, attachment_files_job,
    attachment_files_writable, attachment_storage_view,
};
#[cfg(not(target_arch = "wasm32"))]
pub use backend::default_user_db_path;
pub use backend::semantic_search::embeddings_gpu_enabled;
pub use backend::text_recognition::ocr_gpu_enabled;
pub use backend::style_preview::{
    CITE_PREVIEW_MIN_PX, CITE_PREVIEW_SHARE, CITE_SIDE_BY_SIDE_MIN_PANE_PX, CiteColumns,
    OnlineStylePreview, OnlineStylePreviewStatus, SETTINGS_NAV_WIDTH_PX, SPEED_SAMPLE_NOTE,
    STYLE_PREVIEW_DEBOUNCE, StyleFetcher, StylePreviewState, cite_columns_for_pane,
    cite_preview_column_width, compute_style_preview, compute_style_preview_items,
    default_style_fetcher, format_duration_ms, settings_pane_width, speed_sample_note,
    speed_vs_citeproc_js, timing_sentence,
};
pub use backend::sync_account::{
    MemoryZoteroKeyStore, SyncConflictChoice, SyncFileStorage, SyncFilesMode, WebDavCheck,
    ZOTERO_KEYS_URL, ZoteroKeyStore, ZoteroSyncAccount, ZoteroSyncSettings, key_storage_note,
};
pub use backend::trash_files::{
    TrashConfirm, descendants_count, erase_items_with_storage, trash_counts_now,
};
#[cfg(not(target_arch = "wasm32"))]
pub use backend::zotero_local_sync::{
    ZoteroFolderCandidate, ZoteroFolderCheck, ZoteroFolderSource, ZoteroLocalConflict,
    ZoteroLocalJob, ZoteroLocalReport, ZoteroLocalState, ZoteroLocalStatus, ZoteroLocalView,
    ZoteroLocated, check_zotero_folder, describe_data_dir, locate_zotero_folders,
    locate_zotero_folders_under, zotero_local_dir_in_use,
};
#[cfg(not(target_arch = "wasm32"))]
pub use backend::universal_cite::cite_picker_command;
pub use backend::universal_cite::{
    ForegroundAppFn, RECENT_CITE_STYLES, RichClipboardReader, RichClipboardWriter, SystemPasteFn,
    UNIVERSAL_CITE_DIALOG_KIND, UNIVERSAL_CITE_DIALOG_PREFIX,
};
pub use zn_services::{CiteFolderConfig, CiteFolderStatus, CiteWatchStatus};
pub use zn_doc_cite::{DocWatchConfig, DocWatchEntry, DocWatchMode, is_watchable_document_path};
pub use zn_cite_runtime::{
    CiteprocJsSource, CiteprocJsStatus, RepoStyleEntry, StyleCatalogEntry,
    citeproc_js_download_available, download_and_install_repo_style, fetch_or_load_repo_index,
    search_repo_styles, search_styles, styles_index_cache_path,
};
pub use zn_doc_cite::{
    ClipboardRefreshResult, LATEX_CITE_COMMANDS, ScanDocumentKind, ScanDocumentResult,
    ScanPreviewResult, ScanPreviewRow, UniversalCiteFormat, UniversalCiteItem, UniversalCiteOutput,
    UnmatchedMarker, default_scanned_output_path, format_key_cluster, format_latex_cluster, format_pandoc_cluster,
    format_scannable_cluster, normalize_latex_command,
};
pub use backend::{
    AppState, CitationCopy, CitePreviewRequest, CitePreviewResult, CitePreviewSample,
    ExternalOpenHook, FILTER_QUERY_DEBOUNCE, MetadataHttpHook, PendingReaderJump, SEARCH_IS_SLOW, WebSyncError,
    WebSyncErrorKind, WebSyncHttpHook, WebSyncPhase, WebSyncProgress, WebSyncTracker,
    compute_cite_preview, compute_cite_preview_items, evaluate_saved_search,
    item_matches_condition, item_matches_saved_search, parse_date_ms, sample_preview_item,
    sample_preview_items,
};
pub use backend::{
    DuplicateMergeField, DuplicateMergeItem, DuplicateMergeSession, DuplicateMergeUnion,
    DuplicateMergeValue, ReferenceUpdateEntry, ReferenceUpdateSession, core_error_message,
    field_label, open_duplicate_merge_session, value_text,
};
pub use zn_connector::additems::reference_updates::{
    ChangeKind as ReferenceUpdateChangeKind, FieldDiff as ReferenceUpdateFieldDiff,
    PreprintUpgradeInfo, ReferenceUpdateProposal, UpdateCheckStatus,
};
#[cfg(not(target_arch = "wasm32"))]
pub use backend::{EventOutcome, PLUGIN_TIMER_DEADLINE_MS, PluginEventReport};
#[cfg(not(target_arch = "wasm32"))]
pub use backend::{ExportFullRequest, ExportFullResult, ExportScope};
pub use collection_style::*;
pub use item_menu::{ItemMenuEntry, ItemMenuLayout};
pub use read_aloud::ReadAloudPrefs;
pub use menu_layout::{
    MENU_TOP_INSET, MenuPlacement, SUBMENU_OVERLAP, full_height, item_height, menu_width,
    place_menu, place_submenu,
};
pub use item_sections::{
    DragSectionPayload, ItemSection, SectionDestination, SectionMove, merge_section_order,
    move_section_before, section_order_to_ids, step_section,
};
pub use sidebar_sections::{
    DragSidebarSectionPayload, SidebarSection, merge_sidebar_order, sidebar_order_to_ids,
};
pub use backend::menus_extra::{ExtraAction, ExtraState, GlobalKey, LocateFetchHook, MenuNav, UrlOpenHook};
pub use shortcuts::{
    COMMANDS, Chord, CommandDef, ShortcutError, ShortcutRegistry, platform_keys, platform_keys_for,
};
pub use types::*;
pub use undo::*;
pub use zn_ui_theme::tokens::{
    BasePalette, CardSurfaceStyle, ContrastLevel, CornerStyle, CustomThemeOverrides,
    ItemHeaderStyle, JournalColorStyle, ModeColorOverrides, SectionHeaderStyle, ThemeAppearance,
    TitleFontChoice,
};
#[cfg(not(target_arch = "wasm32"))]
pub use zn_wasm_runtime::PluginInstallPlan;
pub use zn_wasm_runtime::{PluginToolInfo, ToolAgreement, ToolAudience};

pub use zn_db::db::{
    collections::Collection,
    items::{ChildSummary, ItemDetail, ItemGroup, ItemSummary, ItemTag, RelatedItem},
    libraries::Library,
    tags::{TagColor, TagCount},
};

/// Localized display label for a [`ScanDocumentKind`] (translates `zn-doc-cite` enum in UI).
pub fn scan_document_kind_label(kind: ScanDocumentKind) -> zn_i18n::SharedText {
    use zn_i18n::MsgId;
    zn_i18n::t(match kind {
        ScanDocumentKind::Markdown => MsgId::DocScanKindMarkdown,
        ScanDocumentKind::Rtf => MsgId::DocScanKindRtf,
        ScanDocumentKind::Docx => MsgId::DocScanKindDocx,
        ScanDocumentKind::Odt => MsgId::DocScanKindOdt,
    })
}

/// Localized display label for a [`UniversalCiteFormat`] (translates `zn-doc-cite` enum in UI;
/// `LaTeX` and `Pandoc` remain proper format names).
pub fn universal_cite_format_label(fmt: UniversalCiteFormat) -> zn_i18n::SharedText {
    use zn_i18n::{MsgId, SharedText};
    match fmt {
        UniversalCiteFormat::PlainText => zn_i18n::t(MsgId::CiteFmtPlainText),
        UniversalCiteFormat::Formatted => zn_i18n::t(MsgId::CiteFmtRichCitation),
        UniversalCiteFormat::Bibliography => zn_i18n::t(MsgId::CiteFmtBibliography),
        UniversalCiteFormat::Scannable => zn_i18n::t(MsgId::CiteFmtScannable),
        UniversalCiteFormat::CitationKey => zn_i18n::t(MsgId::CiteFmtCitationKey),
        UniversalCiteFormat::Latex | UniversalCiteFormat::Pandoc => SharedText::Static(fmt.label()),
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub use zn_db::files::storage::{BaseDirInfo, BaseDirMode, DEFAULT_AGENT_FOLDER, StoragePatch, StorageView};
#[cfg(not(target_arch = "wasm32"))]
pub use zn_db::files::{name_template::{DEFAULT_FILE_NAME, parts as name_parts}, zotmoov::validate_pattern};
pub use zn_search::search::fts::SearchHit;
pub use zn_search::search::query::MatchedIn;
pub use zn_search::semantic::store::HybridSearchHit;
