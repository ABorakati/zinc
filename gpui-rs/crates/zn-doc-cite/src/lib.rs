//! Citations in documents and notes: finds them in Markdown, RTF, Word and LibreOffice files,
//! the clipboard and watched notes, writes them back formatted, and keeps the files safe while
//! doing so.
//!
//! Formatting goes through [`zn_cite_format::CiteFormatter`], so this crate builds without a
//! citation engine.

pub mod clipboard_refresh;
pub mod doc_scanner;
pub mod doc_scanner_ooxml;
pub mod doc_watch_service;
pub mod note_refresh;
#[cfg(not(target_arch = "wasm32"))]
pub mod note_write;
pub mod universal_cite;

pub use clipboard_refresh::{ClipboardRefreshResult, refresh_clipboard_citations};
pub use doc_scanner::{
    ScanDocumentKind, ScanDocumentOptions, ScanDocumentResult, ScanPreviewResult, ScanPreviewRow,
    ScannedCitationItem, ScannedCluster, UnmatchedMarker, default_scanned_output_path,
    escape_rtf_plain, html_to_markdown, html_to_rtf, parse_markdown_clusters,
    parse_pandoc_cluster_inner, parse_rtf_clusters, parse_scannable_cluster_inner,
    preview_document_bytes, preview_scan_document, scan_and_format_document, scan_document_bytes,
    unescape_rtf_text,
};
#[cfg(not(target_arch = "wasm32"))]
pub use doc_scanner::{preview_document_file, scan_document_file};
pub use doc_scanner_ooxml::{
    html_to_odt_inline, html_to_ooxml_runs, preview_docx_bytes, preview_odt_bytes, scan_docx_bytes,
    scan_odt_bytes,
};
#[cfg(not(target_arch = "wasm32"))]
pub use doc_watch_service::{
    atomic_write_bytes, has_office_lock_file, stat_and_hash_file, write_scan_output,
};
pub use doc_watch_service::{
    DEFAULT_SETTLE_MS, DocFileMeta, DocWatchConfig, DocWatchEntry, DocWatchManager, DocWatchMode,
    DocWatchPollEvent, default_live_cited_output_path, fnv1a_hash, is_watchable_document_path,
    scan_output_path,
};
pub use note_refresh::{
    NoteLibrary, NoteProblem, NoteRefresh, note_may_be_maintained, refresh_note,
};
pub use universal_cite::{
    LATEX_CITE_COMMANDS, UniversalCiteFormat, UniversalCiteItem, UniversalCiteOptions,
    UniversalCiteOutput, ZN_CITE_HREF_PREFIX, ZN_CITE_TAG_PREFIX, app_display_name,
    decode_zn_cite_href, encode_zn_cite_href, format_for_app, format_latex_cluster,
    format_locator_short, format_key_cluster, format_pandoc_cluster, format_scannable_cluster,
    format_universal_cluster, normalize_app_id, normalize_latex_command,
    wrap_citation_html_with_anchor,
};
