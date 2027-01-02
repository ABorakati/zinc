//! Host adapter port traits and strict positive typed read projections.
//!
//! The broker never accepts arbitrary `serde_json::Value` blobs from the host
//! for MCP read responses. Every host read returns a closed, strongly typed
//! projection enum carrying only safe, explicitly enumerated fields (no paths,
//! no tokens, no unfiltered search totals).
//!
//! Wave 1 tests supply in-memory mocks with zero SQLite dependency. Wave 2 will
//! plug in Zinc's real library store behind these same traits.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use serde_json::Value;

use crate::library_tools::AgentFileQuestion;
use crate::error::BrokerError;
use crate::proposal::{ProposalAction, ProposalDigest, ProposalId};
use crate::scope::{AttachmentKey, ItemKey, LibraryId, ResourceTarget, ResourceVersion};

/// Errors returned by a host read or commit adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// Target resource does not exist.
    NotFound,
    /// Host detected a version conflict during commit.
    Conflict,
    /// Host adapter is temporarily unavailable.
    Unavailable(String),
    /// Host adapter refused the operation.
    Denied(String),
    /// Unexpected internal error (message must NOT contain raw paths/tokens).
    Internal(String),
}

impl HostError {
    /// Convert into a safe [`BrokerError`].
    pub fn into_broker_error(self) -> BrokerError {
        match self {
            Self::NotFound => BrokerError::ResourceNotFound,
            Self::Conflict => BrokerError::StaleVersion,
            Self::Unavailable(msg) => BrokerError::HostFailed(msg),
            Self::Denied(_) => BrokerError::ScopeDenied,
            Self::Internal(msg) => BrokerError::HostFailed(msg),
        }
    }
}

/// Key lookup sent to the host to verify kind, library ownership, parent link, and version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceLookup {
    /// Expected library bound to the session.
    pub expected_library_id: LibraryId,
    /// Raw opaque key supplied by the caller.
    pub key: String,
}

/// Host-verified resource metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedResource {
    /// True library owning the resource (broker fails closed if != session library).
    pub library_id: LibraryId,
    /// Verified target kind (Item vs Attachment with optional parent item key).
    pub target: ResourceTarget,
    /// Current monotonic version (and optional content hash).
    pub version: ResourceVersion,
}

/// Typed scoped read request forwarded by the broker to the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopedReadRequest {
    GetItem {
        target: ResourceTarget,
    },
    GetFulltext {
        target: ResourceTarget,
        /// For a paper: the files whose text may be read, or `None` for all.
        files: Option<Vec<AttachmentKey>>,
        max_chars: u64,
        offset: u64,
    },
    GetAnnotations {
        target: ResourceTarget,
    },
    PdfInspect {
        target: ResourceTarget,
        page: Option<u32>,
        mode: Option<String>,
    },
    PdfRenderPage {
        target: ResourceTarget,
        page: u32,
    },
    SearchLibrary {
        library_id: LibraryId,
        query: String,
        limit: u64,
        offset: u64,
    },
    ReadPaper {
        target: ResourceTarget,
        from_line: Option<u32>,
        to_line: Option<u32>,
        section: Option<String>,
        page: Option<u32>,
    },
    FindInPaper {
        target: ResourceTarget,
        query: String,
        limit: u32,
    },
    GetFigure {
        target: ResourceTarget,
        label: String,
    },
    SearchPassages {
        library_id: LibraryId,
        query: String,
        limit: u64,
        keys: Option<Vec<String>>,
    },
}

/// Request arguments passed to [`crate::PdfBackend::read_paper`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadPaperRequest {
    pub from_line: Option<u32>,
    pub to_line: Option<u32>,
    pub section: Option<String>,
    pub page: Option<u32>,
}

/// Where `read_aloud` is to start: at most one of the three is given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceRequest {
    pub section: Option<String>,
    pub page: Option<u32>,
    pub from_line: Option<u32>,
    pub to_line: Option<u32>,
}

/// Where reading starts. As text it reads in English, for the assistant.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpeechFrom {
    Beginning,
    /// The section with this heading.
    Section(String),
    Page(u32),
    /// A line, or the lines up to the second one.
    Lines(u32, Option<u32>),
    /// The paragraph that starts with this word, such as "abstract".
    Paragraph(String),
}

impl std::fmt::Display for SpeechFrom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Beginning => f.write_str("the beginning"),
            Self::Section(title) => write!(f, "the section \u{201c}{title}\u{201d}"),
            Self::Page(page) => write!(f, "page {page}"),
            Self::Lines(line, None) => write!(f, "line {line}"),
            Self::Lines(first, Some(last)) => write!(f, "lines {first}\u{2013}{last}"),
            Self::Paragraph(word) => write!(f, "the {word}"),
        }
    }
}

/// A place in a PDF for Read Aloud: words as `(page, word)`, both from 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechPlace {
    pub from: SpeechFrom,
    pub start: (u32, u32),
    /// The last word to read, `None` to read on.
    pub end: Option<(u32, u32)>,
}

/// Positive creator projection for `get_item`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatorProjection {
    pub creator_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Positive attachment summary (zero file paths or `file://` URIs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentSummaryProjection {
    pub library_id: LibraryId,
    pub key: AttachmentKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub has_file: bool,
    pub has_text: bool,
    pub annotation_count: u32,
}

/// Positive child-note summary projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoteSummaryProjection {
    pub library_id: LibraryId,
    pub key: ItemKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub text: String,
    #[serde(default)]
    pub total_chars: u64,
    #[serde(default)]
    pub truncated: bool,
}

/// Positive item metadata projection for `get_item`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ItemProjection {
    pub library_id: LibraryId,
    pub key: ItemKey,
    pub item_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub creators: Vec<CreatorProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abstract_note: Option<String>,
    /// Allowed only when scheme is `http://` or `https://`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    #[serde(default)]
    pub collections: Vec<String>,
    #[serde(default)]
    pub attachments: Vec<AttachmentSummaryProjection>,
    #[serde(default)]
    pub notes: Vec<NoteSummaryProjection>,
    pub version: ResourceVersion,
}

/// Positive full-text projection for `get_fulltext`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FulltextProjection {
    pub library_id: LibraryId,
    pub target: ResourceTarget,
    pub text: String,
    pub total_chars: u64,
    pub offset: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
}

/// Single positive annotation projection row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationProjection {
    pub library_id: LibraryId,
    pub annotation_id: String,
    pub attachment_key: AttachmentKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_item_key: Option<ItemKey>,
    pub annotation_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Optional canonical PDF evidence pointer (`cite:ITEMKEY#p=PAGE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// Positive annotations list projection for `get_annotations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationsProjection {
    pub library_id: LibraryId,
    pub annotations: Vec<AnnotationProjection>,
}

/// Single outline entry inside [`PdfInspectProjection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfOutlineEntry {
    pub title: String,
    pub page: u32,
}

/// Positive PDF inspection projection for `pdf_inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfInspectProjection {
    pub library_id: LibraryId,
    pub attachment_key: AttachmentKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_item_key: Option<ItemKey>,
    pub page_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default)]
    pub outline: Vec<PdfOutlineEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_text: Option<String>,
    /// Optional canonical PDF evidence pointer (`cite:ITEMKEY#p=PAGE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// Positive rendered page image projection for `pdf_render_page`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PdfPageImageProjection {
    pub library_id: LibraryId,
    pub attachment_key: AttachmentKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_item_key: Option<ItemKey>,
    pub page: u32,
    /// Restricted to `image/png`, `image/jpeg`, or `image/webp` by the broker.
    pub mime_type: String,
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Kind of a search hit for strict item vs attachment scope checking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchHitKind {
    Item,
    Attachment,
}

/// Single positive search hit projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchHitProjection {
    pub library_id: LibraryId,
    pub kind: SearchHitKind,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Optional canonical PDF evidence pointer (`cite:ITEMKEY#p=PAGE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Columns/sources that matched (e.g. `["notes"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_in: Option<Vec<String>>,
    /// Key of the matching child or standalone note when `matched_in` includes `"notes"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
}

/// Positive search result projection from the host.
///
/// Intentionally carries NO `total`, `totalHits`, or `hasMore` field so
/// out-of-scope library counts can never leak across the broker boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchProjection {
    pub library_id: LibraryId,
    pub hits: Vec<SearchHitProjection>,
}

/// Single numbered line entry inside [`PaperReadProjection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperLineProjection {
    pub line: u32,
    pub page: u32,
    pub page_label: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// Text formatted as plain line text (or `"120| text"` in rendered content).
    pub text: String,
    /// Ready-made citation string (e.g. `cite:ABCD1234#L120`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<String>,
}

/// Section outline entry inside [`PaperReadProjection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperSectionProjection {
    pub level: u8,
    pub title: String,
    pub start_line: u32,
    pub end_line: u32,
    pub page: u32,
    pub page_label: String,
}

/// Summary of an indexed figure or table inside [`PaperReadProjection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperFigureSummaryProjection {
    pub label: String,
    pub canonical_key: String,
    pub kind: String,
    pub page: u32,
    pub page_label: String,
    pub line: u32,
    pub caption: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<String>,
}

/// Positive projection for `read_paper`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperReadProjection {
    pub library_id: LibraryId,
    pub attachment_key: AttachmentKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_item_key: Option<ItemKey>,
    pub total_lines: u32,
    pub needs_ocr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(default)]
    pub sections: Vec<PaperSectionProjection>,
    #[serde(default)]
    pub figures: Vec<PaperFigureSummaryProjection>,
    #[serde(default)]
    pub abstract_lines: Vec<PaperLineProjection>,
    #[serde(default)]
    pub lines: Vec<PaperLineProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_from_line: Option<u32>,
    #[serde(default)]
    pub truncated: bool,
    /// Ready-made citation covering the returned range (e.g. `cite:ABCD1234#L120-L122`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<String>,
}

/// Single hit inside [`PaperFindProjection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperFindHitProjection {
    pub line: u32,
    pub page: u32,
    pub page_label: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<String>,
}

/// Positive projection for `find_in_paper`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperFindProjection {
    pub library_id: LibraryId,
    pub attachment_key: AttachmentKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_item_key: Option<ItemKey>,
    pub query: String,
    pub total_lines: u32,
    pub needs_ocr: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(default)]
    pub matches: Vec<PaperFindHitProjection>,
}

/// Positive projection for `get_figure`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaperFigureProjection {
    pub library_id: LibraryId,
    pub attachment_key: AttachmentKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_item_key: Option<ItemKey>,
    pub label: String,
    pub canonical_key: String,
    pub kind: String,
    pub page: u32,
    pub page_label: String,
    pub line: u32,
    pub caption: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_markdown: Option<String>,
    /// Ready-made label citation (e.g. `cite:ABCD1234#fig=2`, `cite:ABCD1234#tbl=1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<String>,
    /// Optional cropped image (`image/png`, `image/jpeg`, or `image/webp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Single passage hit returned by `search_passages`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PassageHitProjection {
    pub library_id: LibraryId,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub page: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub passage: String,
    /// Where it was found: `"hybrid"`, `"fulltext"`, `"semantic"`, `"notes"`, or `"metadata"`.
    pub matched_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Ready-made citation (`cite:KEY#L...` when mapped to lines, otherwise `cite:KEY#p=N`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
}

/// Positive projection for `search_passages`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PassagesSearchProjection {
    pub library_id: LibraryId,
    pub query: String,
    pub semantic_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(default)]
    pub hits: Vec<PassageHitProjection>,
}

/// Optional mapped line range returned by [`crate::PdfBackend::map_passage_to_lines`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedPassageLines {
    /// 1-based page on which `start_line` begins.
    pub page: u32,
    pub start_line: u32,
    pub end_line: u32,
    pub section: Option<String>,
    pub passage: Option<String>,
}

/// Closed typed response returned by [`HostReadPort::execute_read`].
#[derive(Debug, Clone)]
pub enum HostReadOutput {
    Item(ItemProjection),
    Attachment(AttachmentSummaryProjection),
    Fulltext(FulltextProjection),
    Annotations(AnnotationsProjection),
    PdfInspect(PdfInspectProjection),
    PdfRenderPage(PdfPageImageProjection),
    Search(SearchProjection),
    PaperRead(PaperReadProjection),
    PaperFind(PaperFindProjection),
    PaperFigure(PaperFigureProjection),
    Passages(PassagesSearchProjection),
}

/// Immutable commit instruction sent by the broker to [`HostCommitPort::commit_proposal`].
#[derive(Debug, Clone)]
pub struct CommitRequest {
    pub proposal_id: ProposalId,
    pub digest: ProposalDigest,
    pub target: ResourceTarget,
    pub expected_version: ResourceVersion,
    pub action: ProposalAction,
}

/// Honest outcome of a host commit attempt (never fake success).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOutcome {
    /// Host atomically verified `expected_version` and applied the change.
    Committed { new_version: ResourceVersion },
    /// Host detected the resource version changed before commit.
    Stale { actual_version: ResourceVersion },
    /// Host refused the commit.
    Denied(String),
}

/// Every key a search may cover.
#[derive(Debug, Clone, Default)]
pub struct LibraryKeys {
    pub items: BTreeSet<ItemKey>,
    pub attachments: BTreeSet<AttachmentKey>,
    /// Notes that belong to no paper.
    pub notes: BTreeSet<ItemKey>,
}

/// Host read port executed only after broker authentication, allowlist, and scope checks.
pub trait HostReadPort: Send + Sync {
    /// Resolve an opaque key to its true library, kind, parent binding, and version.
    fn resolve_resource(&self, lookup: &ResourceLookup) -> Result<ResolvedResource, HostError>;

    /// Pick the attachment that holds a paper's readable PDF, from in-scope `candidates`.
    fn paper_attachment(
        &self,
        candidates: &[AttachmentKey],
    ) -> Result<Option<AttachmentKey>, HostError> {
        Ok(candidates.first().cloned())
    }

    /// Why [`Self::paper_attachment`] found none of `candidates`, as advice to the assistant.
    fn why_no_pdf(&self, _candidates: &[AttachmentKey]) -> Result<&'static str, HostError> {
        Ok("this paper has no PDF")
    }

    /// Every key of a library, for a session that is not limited to listed papers.
    fn library_keys(&self, _library_id: LibraryId) -> Result<LibraryKeys, HostError> {
        Ok(LibraryKeys::default())
    }

    /// The files of one paper.
    fn attachments_of(&self, _item: &ItemKey) -> Result<Vec<AttachmentKey>, HostError> {
        Ok(Vec::new())
    }

    /// Titles of papers and notes and names of collections, for the approval question.
    fn names(&self, _keys: Vec<String>) -> Result<HashMap<String, String>, HostError> {
        Ok(HashMap::new())
    }

    /// The number of pages of an already-authorized PDF.
    fn paper_pages(&self, _target: &ResourceTarget) -> Result<u32, HostError> {
        Err(HostError::Unavailable("The number of pages is not known.".to_owned()))
    }

    /// A page of an already-authorized PDF as a base64 PNG, about 1000 pixels wide.
    fn page_picture(&self, _target: &ResourceTarget, _page: u32) -> Result<String, HostError> {
        Err(HostError::Unavailable("Zinc cannot draw pages here.".to_owned()))
    }

    /// Where Read Aloud starts and stops for `at` in an already-authorized PDF.
    fn speech_place(
        &self,
        _target: &ResourceTarget,
        _at: &PlaceRequest,
    ) -> Result<SpeechPlace, HostError> {
        Err(HostError::Unavailable("Zinc cannot read aloud here.".to_owned()))
    }

    /// Why a call of `_tool`, which makes or changes AI notes, needs the user's answer.
    fn agent_file_question(&self, _tool: String, _args: Value) -> Result<Option<AgentFileQuestion>, HostError> {
        Ok(None)
    }

    /// Execute a validated scoped read request and return a positive typed projection.
    fn execute_read(&self, req: &ScopedReadRequest) -> Result<HostReadOutput, HostError>;

    /// Execute a scoped search filtered to the session's allowed items and attachments
    /// before applying `limit` and `offset`, preventing out-of-scope hits from starving
    /// in-scope results. Defaults to [`Self::execute_read`] for simple adapters.
    fn execute_scoped_search(
        &self,
        req: &ScopedReadRequest,
        _allowed_items: &BTreeSet<ItemKey>,
        _allowed_attachments: &BTreeSet<AttachmentKey>,
    ) -> Result<HostReadOutput, HostError> {
        self.execute_read(req)
    }

    /// Variant of [`Self::execute_scoped_search`] that also includes read-only
    /// `allowed_notes` keys (child and standalone notes inside the session scope).
    fn execute_scoped_search_with_notes(
        &self,
        req: &ScopedReadRequest,
        allowed_items: &BTreeSet<ItemKey>,
        allowed_attachments: &BTreeSet<AttachmentKey>,
        _allowed_notes: &BTreeSet<ItemKey>,
    ) -> Result<HostReadOutput, HostError> {
        self.execute_scoped_search(req, allowed_items, allowed_attachments)
    }
}

/// Host commit port invoked exclusively via trusted host-only broker APIs.
pub trait HostCommitPort: Send + Sync {
    /// Fetch the authoritative current version of `target`.
    fn current_version(&self, target: &ResourceTarget) -> Result<ResourceVersion, HostError>;

    /// Atomically compare `expected_version` and apply `action` once.
    fn commit_proposal(&self, req: &CommitRequest) -> Result<CommitOutcome, HostError>;
}
