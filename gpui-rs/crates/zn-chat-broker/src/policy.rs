//! Closed MCP tool allowlist, JSON schemas, and strict argument validation.
//!
//! Only explicitly enumerated scoped read tools and immutable proposal tools
//! exist at the broker boundary. Every other tool name — including Zinc write
//! tools, `get_file_path`, plugin tools, document citation scans, approval/commit
//! operations, and unknown strings — is unconditionally denied.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::BrokerError;
use crate::host::PlaceRequest;
use crate::proposal::ProposalAction;
use crate::sanitize::contains_forbidden_input_value;
use crate::scope::{AttachmentKey, ItemKey, LibraryId, ResourceVersion, SessionScope};

/// Maximum characters allowed for `get_fulltext`.
pub const MAX_TEXT_CHARS: u64 = 100_000;
/// Default characters returned by `get_fulltext`.
pub const DEFAULT_TEXT_CHARS: u64 = 20_000;
/// Maximum `search_library` limit per call.
pub const MAX_SEARCH_LIMIT: u64 = 50;
/// Maximum tags in one tag proposal.
pub const MAX_TAGS_PER_PROPOSAL: usize = 32;
/// Maximum length of a single tag string.
pub const MAX_TAG_LEN: usize = 128;
/// Maximum text length for note/annotation/comment proposals.
pub const MAX_NOTE_BYTES: usize = 64 * 1024;
/// Maximum length of a search query.
pub const MAX_QUERY_LEN: usize = 512;
/// Maximum allowed PDF page number.
pub const MAX_PDF_PAGE: u32 = 20_000;
/// Maximum number of lines returned by a single `read_paper` call.
pub const MAX_PAPER_LINES: u32 = 150;
/// Maximum characters returned by a single `read_paper` call.
pub const MAX_PAPER_CHARS: usize = 16_000;
/// Maximum accepted 1-based line number for `read_paper`.
pub const MAX_PAPER_LINE_NUM: u32 = 1_000_000;
/// Maximum matches returned by `find_in_paper`.
pub const MAX_PAPER_FIND_LIMIT: u32 = 50;
/// Maximum length of a figure/table label argument.
pub const MAX_FIGURE_LABEL_LEN: usize = 64;

/// Closed set of host-mediated scoped read tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadTool {
    GetItem,
    GetFulltext,
    GetAnnotations,
    PdfInspect,
    PdfRenderPage,
    SearchLibrary,
    ReadPaper,
    FindInPaper,
    GetFigure,
    SearchPassages,
    /// Several pages of a PDF as pictures ([`crate::paper_tools`]).
    LookAtPages,
    /// Read a paper aloud to the user ([`crate::paper_tools`]).
    ReadAloud,
}

impl ReadTool {
    /// Exact MCP tool name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GetItem => "get_item",
            Self::GetFulltext => "get_fulltext",
            Self::GetAnnotations => "get_annotations",
            Self::PdfInspect => "pdf_inspect",
            Self::PdfRenderPage => "pdf_render_page",
            Self::SearchLibrary => "search_library",
            Self::ReadPaper => "read_paper",
            Self::FindInPaper => "find_in_paper",
            Self::GetFigure => "get_figure",
            Self::SearchPassages => "search_passages",
            Self::LookAtPages => "look_at_pages",
            Self::ReadAloud => "read_aloud",
        }
    }

    /// MCP tool definition (`additionalProperties: false` strictly enforced).
    pub fn tool_def(self) -> Value {
        let key_prop = json!({
            "type": "string",
            "minLength": 1,
            "maxLength": 64,
            "description": "Scoped item or attachment key"
        });
        let (title, description, input_schema) = match self {
            Self::GetItem => (
                "Get scoped item",
                "Read sanitized metadata for an in-scope item or attachment. File paths and tokens are omitted.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                    },
                    "required": ["key"]
                }),
            ),
            Self::GetFulltext => (
                "Get scoped full text",
                "Read extracted text for an in-scope attachment or parent item.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "maxChars": { "type": "integer", "minimum": 1, "maximum": MAX_TEXT_CHARS },
                        "offset": { "type": "integer", "minimum": 0 }
                    },
                    "required": ["key"]
                }),
            ),
            Self::GetAnnotations => (
                "Get scoped annotations",
                "Read highlights and notes for an in-scope attachment or parent item.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                    },
                    "required": ["key"]
                }),
            ),
            Self::PdfInspect => (
                "Inspect scoped PDF",
                "Read sanitized PDF metadata, outline, or page text for an in-scope PDF attachment.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "page": { "type": "integer", "minimum": 1, "maximum": MAX_PDF_PAGE },
                        "mode": { "type": "string", "enum": ["info", "outline", "page_text"] }
                    },
                    "required": ["key"]
                }),
            ),
            Self::PdfRenderPage => (
                "Render scoped PDF page",
                "Render a single page image of an in-scope PDF attachment.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "page": { "type": "integer", "minimum": 1, "maximum": MAX_PDF_PAGE }
                    },
                    "required": ["key", "page"]
                }),
            ),
            Self::SearchLibrary => (
                "Search scoped session sources",
                "Search within the session's bound library; results are strictly filtered to in-scope items and attachments.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "query": { "type": "string", "minLength": 1, "maxLength": MAX_QUERY_LEN },
                        "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT },
                        "offset": { "type": "integer", "minimum": 0 }
                    },
                    "required": ["query"]
                }),
            ),
            Self::ReadPaper => (
                "Read scoped paper as numbered lines",
                "Read a scoped paper as numbered Markdown lines built from Reading View. Order: call search_passages first across your scope, then read_paper around the hit (or without a range for the outline, abstract, and list of figures and tables), then answer with the returned line citation (e.g. cite:ITEMKEY#L120-L122). Cite figures and tables by label (e.g. cite:ITEMKEY#fig=2, cite:ITEMKEY#tbl=1). Never invent line numbers.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "from_line": { "type": "integer", "minimum": 1, "maximum": MAX_PAPER_LINE_NUM },
                        "to_line": { "type": "integer", "minimum": 1, "maximum": MAX_PAPER_LINE_NUM },
                        "section": { "type": "string", "minLength": 1, "maxLength": 256 },
                        "page": { "type": "integer", "minimum": 1, "maximum": MAX_PDF_PAGE }
                    },
                    "required": ["key"]
                }),
            ),
            Self::FindInPaper => (
                "Find numbered lines in scoped paper",
                "Search inside a scoped paper and return matching numbered lines with section, page, and ready-made citations (falling back to that paper's chunks if no exact word matches). Order: call search_passages first, then find_in_paper/read_paper around the hit, then answer with the citation. Cite figures and tables by label and never invent line numbers.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "query": { "type": "string", "minLength": 1, "maxLength": MAX_QUERY_LEN },
                        "limit": { "type": "integer", "minimum": 1, "maximum": MAX_PAPER_FIND_LIMIT }
                    },
                    "required": ["key", "query"]
                }),
            ),
            Self::SearchPassages => (
                "Search passages across scoped papers",
                "Find the best matching passages across all papers in the session scope using Zinc's full-text and meaning indices (best first). Order: call search_passages first, then read_paper around the hit (or find_in_paper if only a page citation is returned), then answer with the returned citation (cite:ITEMKEY#L... or cite:ITEMKEY#p=N). Never invent line numbers.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "query": { "type": "string", "minLength": 1, "maxLength": MAX_QUERY_LEN },
                        "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT },
                        "keys": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": 64,
                            "items": { "type": "string", "minLength": 1, "maxLength": 64 }
                        }
                    },
                    "required": ["query"]
                }),
            ),
            Self::LookAtPages => (
                "Look at pages as pictures",
                "See pages of an in-scope PDF as pictures: use it for scanned pages with no text, and for layout, figures or formulas the text does not give. Never guess what such a page says. Give the whole range you need in first and last: Zinc returns five pages per call. Looking at many pages costs the user much more than reading text, so Zinc asks them first; read the text where it is enough.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "first": { "type": "integer", "minimum": 1, "maximum": MAX_PDF_PAGE },
                        "last": { "type": "integer", "minimum": 1, "maximum": MAX_PDF_PAGE }
                    },
                    "required": ["key"]
                }),
            ),
            Self::ReadAloud => (
                "Read a paper aloud",
                "Read an in-scope paper aloud to the user with Zinc's Read Aloud, which opens the PDF and highlights what it reads. Call it only when the user asks in their message to have something read to them. Give one start: section (for example \"Abstract\" or \"Methods\"; reading stops at its end), page, or from_line with to_line (line numbers of read_paper). Without a start it reads from the beginning. For the abstract always give section \"Abstract\": Zinc finds it also when the outline lists no such heading. Do not repeat the text in your answer.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "section": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 256,
                            "description": "A heading from the outline. Use \"Abstract\" for the abstract, also when the outline has no such heading."
                        },
                        "page": { "type": "integer", "minimum": 1, "maximum": MAX_PDF_PAGE },
                        "from_line": { "type": "integer", "minimum": 1, "maximum": MAX_PAPER_LINE_NUM },
                        "to_line": { "type": "integer", "minimum": 1, "maximum": MAX_PAPER_LINE_NUM }
                    },
                    "required": ["key"]
                }),
            ),
            Self::GetFigure => (
                "Get scoped figure or table",
                "Retrieve a figure or table caption, page, ready-made citation, Markdown table (for tables), and cropped image from a scoped paper. Always cite figures and tables by their returned label citation (e.g. cite:ITEMKEY#fig=2, cite:ITEMKEY#fig=S1, cite:ITEMKEY#tbl=1). Never invent line numbers or labels.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "label": { "type": "string", "minLength": 1, "maxLength": MAX_FIGURE_LABEL_LEN }
                    },
                    "required": ["key", "label"]
                }),
            ),
        };
        json!({
            "name": self.as_str(),
            "title": title,
            "description": description,
            "inputSchema": input_schema,
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        })
    }
}

/// Closed set of immutable proposal tools (never mutate host state directly).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    UpdateItem,
    AddTags,
    RemoveTags,
    CreateAnnotation,
    AddNote,
}

impl ProposalKind {
    /// Exact MCP tool name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpdateItem => "propose_update_item",
            Self::AddTags => "propose_add_tags",
            Self::RemoveTags => "propose_remove_tags",
            Self::CreateAnnotation => "propose_create_annotation",
            Self::AddNote => "propose_add_note",
        }
    }

    /// MCP tool definition (`additionalProperties: false` strictly enforced).
    pub fn tool_def(self) -> Value {
        let key_prop = json!({
            "type": "string",
            "minLength": 1,
            "maxLength": 64,
            "description": "Scoped item or attachment key"
        });
        let expected_version_prop = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "revision": { "type": "integer", "minimum": 0 },
                "content_hash": { "type": "string", "minLength": 1, "maxLength": 128 }
            },
            "required": ["revision"]
        });
        let (title, description, input_schema) = match self {
            Self::UpdateItem => (
                "Propose item metadata update",
                "Stage an immutable metadata update proposal for trusted host approval. Does not modify the library.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "fields": {
                            "type": "object",
                            "minProperties": 1,
                            "additionalProperties": { "type": "string", "maxLength": 16384 }
                        },
                        "expectedVersion": expected_version_prop,
                        "rationale": { "type": "string", "maxLength": 1024 }
                    },
                    "required": ["key", "fields"]
                }),
            ),
            Self::AddTags => (
                "Propose adding tags",
                "Stage an immutable add-tags proposal for trusted host approval. Does not modify the library.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "tags": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": MAX_TAGS_PER_PROPOSAL,
                            "items": { "type": "string", "minLength": 1, "maxLength": MAX_TAG_LEN }
                        },
                        "expectedVersion": expected_version_prop,
                        "rationale": { "type": "string", "maxLength": 1024 }
                    },
                    "required": ["key", "tags"]
                }),
            ),
            Self::RemoveTags => (
                "Propose removing tags",
                "Stage an immutable remove-tags proposal for trusted host approval. Does not modify the library.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "tags": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": MAX_TAGS_PER_PROPOSAL,
                            "items": { "type": "string", "minLength": 1, "maxLength": MAX_TAG_LEN }
                        },
                        "expectedVersion": expected_version_prop,
                        "rationale": { "type": "string", "maxLength": 1024 }
                    },
                    "required": ["key", "tags"]
                }),
            ),
            Self::CreateAnnotation => (
                "Propose PDF annotation",
                "Stage an immutable annotation proposal for an in-scope attachment. Does not modify the library.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "page": { "type": "integer", "minimum": 1, "maximum": MAX_PDF_PAGE },
                        "annotationType": { "type": "string", "enum": ["highlight", "underline", "note"] },
                        "text": { "type": "string", "maxLength": MAX_NOTE_BYTES },
                        "comment": { "type": "string", "maxLength": MAX_NOTE_BYTES },
                        "color": { "type": "string", "maxLength": 32 },
                        "expectedVersion": expected_version_prop,
                        "rationale": { "type": "string", "maxLength": 1024 }
                    },
                    "required": ["key", "page", "annotationType"]
                }),
            ),
            Self::AddNote => (
                "Propose child note",
                "Stage an immutable child note proposal for an in-scope item. Does not modify the library.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "key": key_prop,
                        "body": { "type": "string", "minLength": 1, "maxLength": MAX_NOTE_BYTES },
                        "expectedVersion": expected_version_prop,
                        "rationale": { "type": "string", "maxLength": 1024 }
                    },
                    "required": ["key", "body"]
                }),
            ),
        };
        json!({
            "name": self.as_str(),
            "title": title,
            "description": description,
            "inputSchema": input_schema,
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        })
    }
}

/// Union of all tools permitted by the broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolId {
    Read(ReadTool),
    Proposal(ProposalKind),
}

/// Parse an exact MCP tool name against the closed broker allowlist.
///
/// Any unknown tool, write tool, `get_file_path`, plugin tool, admin tool,
/// whitespace-padded name, or case variant is unconditionally denied.
pub fn parse_tool_name(name: &str) -> Result<ToolId, BrokerError> {
    match name {
        "get_item" => Ok(ToolId::Read(ReadTool::GetItem)),
        "get_fulltext" => Ok(ToolId::Read(ReadTool::GetFulltext)),
        "get_annotations" => Ok(ToolId::Read(ReadTool::GetAnnotations)),
        "pdf_inspect" => Ok(ToolId::Read(ReadTool::PdfInspect)),
        "pdf_render_page" => Ok(ToolId::Read(ReadTool::PdfRenderPage)),
        "search_library" => Ok(ToolId::Read(ReadTool::SearchLibrary)),
        "read_paper" => Ok(ToolId::Read(ReadTool::ReadPaper)),
        "look_at_pages" => Ok(ToolId::Read(ReadTool::LookAtPages)),
        "read_aloud" => Ok(ToolId::Read(ReadTool::ReadAloud)),
        "find_in_paper" => Ok(ToolId::Read(ReadTool::FindInPaper)),
        "get_figure" => Ok(ToolId::Read(ReadTool::GetFigure)),
        "search_passages" => Ok(ToolId::Read(ReadTool::SearchPassages)),
        "propose_update_item" => Ok(ToolId::Proposal(ProposalKind::UpdateItem)),
        "propose_add_tags" => Ok(ToolId::Proposal(ProposalKind::AddTags)),
        "propose_remove_tags" => Ok(ToolId::Proposal(ProposalKind::RemoveTags)),
        "propose_create_annotation" => Ok(ToolId::Proposal(ProposalKind::CreateAnnotation)),
        "propose_add_note" => Ok(ToolId::Proposal(ProposalKind::AddNote)),
        _ => Err(BrokerError::ToolDenied),
    }
}

/// Build the exact `tools/list` array for a session scope.
pub fn list_tools_for_scope(scope: &SessionScope) -> Vec<Value> {
    let mut out = Vec::new();
    for tool in &scope.allowed_read_tools {
        if scope.is_read_tool_allowed(*tool) {
            out.push(tool.tool_def());
        }
    }
    for kind in &scope.allowed_proposal_kinds {
        if scope.is_proposal_kind_allowed(*kind) {
            out.push(kind.tool_def());
        }
    }
    out
}

/// Allowed editable metadata field names for `propose_update_item`.
const ALLOWED_METADATA_FIELDS: &[&str] = &[
    "title",
    "shortTitle",
    "abstractNote",
    "date",
    "DOI",
    "ISSN",
    "ISBN",
    "language",
    "publicationTitle",
    "journalAbbreviation",
    "volume",
    "issue",
    "pages",
    "publisher",
    "place",
    "edition",
    "extra",
    "url",
];

fn ensure_only_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), BrokerError> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(BrokerError::InvalidArgument("unknown argument field"));
        }
    }
    Ok(())
}

fn require_object(args: &Value) -> Result<&Map<String, Value>, BrokerError> {
    args.as_object()
        .ok_or(BrokerError::InvalidArgument("arguments must be an object"))
}

fn require_key(obj: &Map<String, Value>) -> Result<String, BrokerError> {
    let raw = obj
        .get("key")
        .and_then(Value::as_str)
        .ok_or(BrokerError::InvalidArgument("missing key argument"))?;
    // Validate syntax strictly through ItemKey/AttachmentKey validator.
    let _ = ItemKey::new(raw)?;
    Ok(raw.to_owned())
}

fn opt_u64(obj: &Map<String, Value>, name: &str, max: u64) -> Result<Option<u64>, BrokerError> {
    match obj.get(name) {
        None => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or(BrokerError::InvalidArgument("expected non-negative integer"))?;
            if n > max {
                return Err(BrokerError::LimitExceeded("numeric argument out of bounds"));
            }
            Ok(Some(n))
        }
    }
}

fn opt_expected_version(obj: &Map<String, Value>) -> Result<Option<ResourceVersion>, BrokerError> {
    let Some(v) = obj.get("expectedVersion") else {
        return Ok(None);
    };
    let parsed: ResourceVersion = serde_json::from_value(v.clone())
        .map_err(|_| BrokerError::InvalidArgument("invalid expectedVersion"))?;
    Ok(Some(parsed))
}

fn opt_rationale(obj: &Map<String, Value>) -> Result<Option<String>, BrokerError> {
    let Some(v) = obj.get("rationale") else {
        return Ok(None);
    };
    let s = v
        .as_str()
        .ok_or(BrokerError::InvalidArgument("rationale must be a string"))?;
    if s.len() > 1024 {
        return Err(BrokerError::LimitExceeded("rationale too long"));
    }
    Ok(Some(s.to_owned()))
}

/// Validated read tool invocation before host resolution.
#[derive(Debug, Clone)]
pub(crate) enum ParsedReadCall {
    ByKey {
        tool: ReadTool,
        key: String,
        max_chars: Option<u64>,
        offset: Option<u64>,
        page: Option<u32>,
        mode: Option<String>,
    },
    Search {
        library_id: LibraryId,
        query: String,
        limit: u64,
        offset: u64,
    },
    ReadPaper {
        key: String,
        from_line: Option<u32>,
        to_line: Option<u32>,
        section: Option<String>,
        page: Option<u32>,
    },
    FindInPaper {
        key: String,
        query: String,
        limit: u32,
    },
    GetFigure {
        key: String,
        label: String,
    },
    LookAtPages {
        key: String,
        first: u32,
        /// `None` for one call's worth.
        last: Option<u32>,
    },
    ReadAloud {
        key: String,
        at: PlaceRequest,
    },
    SearchPassages {
        library_id: LibraryId,
        query: String,
        limit: u64,
        keys: Option<Vec<String>>,
    },
}

pub(crate) fn parse_read_call(
    tool: ReadTool,
    args: &Value,
    scope: &SessionScope,
    forbidden_secrets: &[String],
) -> Result<ParsedReadCall, BrokerError> {
    contains_forbidden_input_value(args, forbidden_secrets)?;
    let obj = require_object(args)?;
    // Models also send these as text, and the line fields as `read_paper` spells them in its results.
    let page_number = |name: &str, max: u32| -> Result<Option<u32>, BrokerError> {
        let spelled = match name {
            "from_line" => "fromLine",
            "to_line" => "toLine",
            _ => name,
        };
        let Some(value) = obj.get(name).or_else(|| obj.get(spelled)) else {
            return Ok(None);
        };
        let number = value
            .as_u64()
            .or_else(|| value.as_str()?.trim().parse().ok())
            .ok_or(BrokerError::InvalidArgument("expected a page or line number"))?;
        match number {
            0 => Err(BrokerError::InvalidArgument("page and line numbers start at 1")),
            n if n > u64::from(max) => {
                Err(BrokerError::LimitExceeded("numeric argument out of bounds"))
            }
            n => Ok(Some(n as u32)),
        }
    };
    match tool {
        ReadTool::LookAtPages => {
            ensure_only_keys(obj, &["key", "first", "last"])?;
            let key = require_key(obj)?;
            let first = page_number("first", MAX_PDF_PAGE)?.unwrap_or(1);
            let last = page_number("last", MAX_PDF_PAGE)?;
            if last.is_some_and(|last| last < first) {
                return Err(BrokerError::InvalidArgument("last must not be before first"));
            }
            Ok(ParsedReadCall::LookAtPages { key, first, last })
        }
        ReadTool::ReadAloud => {
            ensure_only_keys(
                obj,
                &["key", "section", "page", "from_line", "to_line", "fromLine", "toLine"],
            )?;
            let key = require_key(obj)?;
            let section = match obj.get("section") {
                None => None,
                Some(v) => Some(
                    v.as_str()
                        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
                        .ok_or(BrokerError::InvalidArgument("section must be a short name"))?
                        .to_owned(),
                ),
            };
            let at = PlaceRequest {
                section,
                page: page_number("page", MAX_PDF_PAGE)?,
                from_line: page_number("from_line", MAX_PAPER_LINE_NUM)?,
                to_line: page_number("to_line", MAX_PAPER_LINE_NUM)?,
            };
            let starts = [at.section.is_some(), at.page.is_some(), at.from_line.is_some()];
            if starts.iter().filter(|given| **given).count() > 1 {
                return Err(BrokerError::InvalidArgument(
                    "give only one of section, page and from_line",
                ));
            }
            if at.to_line.is_some() && (at.from_line.is_none() || at.to_line < at.from_line) {
                return Err(BrokerError::InvalidArgument(
                    "to_line goes with from_line, after it",
                ));
            }
            Ok(ParsedReadCall::ReadAloud { key, at })
        }
        ReadTool::GetItem | ReadTool::GetAnnotations => {
            ensure_only_keys(obj, &["key"])?;
            let key = require_key(obj)?;
            Ok(ParsedReadCall::ByKey {
                tool,
                key,
                max_chars: None,
                offset: None,
                page: None,
                mode: None,
            })
        }
        ReadTool::GetFulltext => {
            ensure_only_keys(obj, &["key", "maxChars", "offset"])?;
            let key = require_key(obj)?;
            let max_chars = opt_u64(obj, "maxChars", MAX_TEXT_CHARS)?.or(Some(DEFAULT_TEXT_CHARS));
            if max_chars == Some(0) {
                return Err(BrokerError::InvalidArgument("maxChars must be >= 1"));
            }
            let offset = opt_u64(obj, "offset", u64::MAX)?.or(Some(0));
            Ok(ParsedReadCall::ByKey {
                tool,
                key,
                max_chars,
                offset,
                page: None,
                mode: None,
            })
        }
        ReadTool::PdfInspect => {
            ensure_only_keys(obj, &["key", "page", "mode"])?;
            let key = require_key(obj)?;
            let page = opt_u64(obj, "page", MAX_PDF_PAGE as u64)?.map(|p| p as u32);
            if page == Some(0) {
                return Err(BrokerError::InvalidArgument("page must be >= 1"));
            }
            let mode = match obj.get("mode") {
                None => None,
                Some(v) => {
                    let m = v
                        .as_str()
                        .ok_or(BrokerError::InvalidArgument("mode must be a string"))?;
                    if !matches!(m, "info" | "outline" | "page_text") {
                        return Err(BrokerError::InvalidArgument("invalid pdf_inspect mode"));
                    }
                    Some(m.to_owned())
                }
            };
            Ok(ParsedReadCall::ByKey {
                tool,
                key,
                max_chars: None,
                offset: None,
                page,
                mode,
            })
        }
        ReadTool::PdfRenderPage => {
            ensure_only_keys(obj, &["key", "page"])?;
            let key = require_key(obj)?;
            let page = opt_u64(obj, "page", MAX_PDF_PAGE as u64)?
                .ok_or(BrokerError::InvalidArgument("missing page argument"))? as u32;
            if page == 0 {
                return Err(BrokerError::InvalidArgument("page must be >= 1"));
            }
            Ok(ParsedReadCall::ByKey {
                tool,
                key,
                max_chars: None,
                offset: None,
                page: Some(page),
                mode: None,
            })
        }
        ReadTool::SearchLibrary => {
            ensure_only_keys(obj, &["query", "limit", "offset"])?;
            let query = obj
                .get("query")
                .and_then(Value::as_str)
                .ok_or(BrokerError::InvalidArgument("missing query argument"))?;
            if query.trim().is_empty() {
                return Err(BrokerError::InvalidArgument("query must not be empty"));
            }
            if query.len() > MAX_QUERY_LEN {
                return Err(BrokerError::LimitExceeded("query too long"));
            }
            let limit = opt_u64(obj, "limit", MAX_SEARCH_LIMIT)?.unwrap_or(20);
            if limit == 0 {
                return Err(BrokerError::InvalidArgument("limit must be >= 1"));
            }
            let offset = opt_u64(obj, "offset", 10_000)?.unwrap_or(0);
            Ok(ParsedReadCall::Search {
                library_id: scope.library_id,
                query: query.to_owned(),
                limit,
                offset,
            })
        }
        ReadTool::ReadPaper => {
            ensure_only_keys(obj, &["key", "from_line", "to_line", "section", "page"])?;
            let key = require_key(obj)?;
            let from_line = opt_u64(obj, "from_line", MAX_PAPER_LINE_NUM as u64)?.map(|n| n as u32);
            if from_line == Some(0) {
                return Err(BrokerError::InvalidArgument("from_line must be >= 1"));
            }
            let to_line = opt_u64(obj, "to_line", MAX_PAPER_LINE_NUM as u64)?.map(|n| n as u32);
            if to_line == Some(0) {
                return Err(BrokerError::InvalidArgument("to_line must be >= 1"));
            }
            if let (Some(f), Some(t)) = (from_line, to_line)
                && f > t
            {
                return Err(BrokerError::InvalidArgument("from_line must be <= to_line"));
            }
            let section = match obj.get("section") {
                None => None,
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or(BrokerError::InvalidArgument("section must be a string"))?
                        .trim();
                    if s.is_empty() || s.len() > 256 {
                        return Err(BrokerError::InvalidArgument("invalid section length"));
                    }
                    Some(s.to_owned())
                }
            };
            let page = opt_u64(obj, "page", MAX_PDF_PAGE as u64)?.map(|p| p as u32);
            if page == Some(0) {
                return Err(BrokerError::InvalidArgument("page must be >= 1"));
            }
            Ok(ParsedReadCall::ReadPaper {
                key,
                from_line,
                to_line,
                section,
                page,
            })
        }
        ReadTool::FindInPaper => {
            ensure_only_keys(obj, &["key", "query", "limit"])?;
            let key = require_key(obj)?;
            let query = obj
                .get("query")
                .and_then(Value::as_str)
                .ok_or(BrokerError::InvalidArgument("missing query argument"))?;
            if query.trim().is_empty() {
                return Err(BrokerError::InvalidArgument("query must not be empty"));
            }
            if query.len() > MAX_QUERY_LEN {
                return Err(BrokerError::LimitExceeded("query too long"));
            }
            let limit = opt_u64(obj, "limit", MAX_PAPER_FIND_LIMIT as u64)?
                .unwrap_or(20) as u32;
            if limit == 0 {
                return Err(BrokerError::InvalidArgument("limit must be >= 1"));
            }
            Ok(ParsedReadCall::FindInPaper {
                key,
                query: query.to_owned(),
                limit,
            })
        }
        ReadTool::GetFigure => {
            ensure_only_keys(obj, &["key", "label"])?;
            let key = require_key(obj)?;
            let label = obj
                .get("label")
                .and_then(Value::as_str)
                .ok_or(BrokerError::InvalidArgument("missing label argument"))?
                .trim();
            if label.is_empty() || label.len() > MAX_FIGURE_LABEL_LEN {
                return Err(BrokerError::InvalidArgument("invalid figure/table label"));
            }
            Ok(ParsedReadCall::GetFigure {
                key,
                label: label.to_owned(),
            })
        }
        ReadTool::SearchPassages => {
            ensure_only_keys(obj, &["query", "limit", "keys"])?;
            let query = obj
                .get("query")
                .and_then(Value::as_str)
                .ok_or(BrokerError::InvalidArgument("missing query argument"))?;
            if query.trim().is_empty() {
                return Err(BrokerError::InvalidArgument("query must not be empty"));
            }
            if query.len() > MAX_QUERY_LEN {
                return Err(BrokerError::LimitExceeded("query too long"));
            }
            let limit = opt_u64(obj, "limit", MAX_SEARCH_LIMIT)?.unwrap_or(12);
            if limit == 0 {
                return Err(BrokerError::InvalidArgument("limit must be >= 1"));
            }
            let keys = match obj.get("keys") {
                None => None,
                Some(v) => {
                    let arr = v
                        .as_array()
                        .ok_or(BrokerError::InvalidArgument("keys must be an array"))?;
                    if arr.is_empty() || arr.len() > 64 {
                        return Err(BrokerError::LimitExceeded("keys count out of bounds"));
                    }
                    let mut out = Vec::with_capacity(arr.len());
                    for item in arr {
                        let s = item
                            .as_str()
                            .ok_or(BrokerError::InvalidArgument("key must be a string"))?;
                        let _ = ItemKey::new(s)?;
                        out.push(s.to_owned());
                    }
                    Some(out)
                }
            };
            Ok(ParsedReadCall::SearchPassages {
                library_id: scope.library_id,
                query: query.to_owned(),
                limit,
                keys,
            })
        }
    }
}

/// Validated proposal tool invocation before host resource resolution.
#[derive(Debug, Clone)]
pub(crate) struct ParsedProposalCall {
    pub key: String,
    pub action: ProposalAction,
    pub expected_version: Option<ResourceVersion>,
    pub rationale: Option<String>,
}

fn parse_tags(obj: &Map<String, Value>) -> Result<Vec<String>, BrokerError> {
    let arr = obj
        .get("tags")
        .and_then(Value::as_array)
        .ok_or(BrokerError::InvalidArgument("missing tags array"))?;
    if arr.is_empty() || arr.len() > MAX_TAGS_PER_PROPOSAL {
        return Err(BrokerError::LimitExceeded("tags count out of bounds"));
    }
    let mut tags = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or(BrokerError::InvalidArgument("tag must be a string"))?
            .trim();
        if s.is_empty() || s.len() > MAX_TAG_LEN {
            return Err(BrokerError::InvalidArgument("invalid tag length"));
        }
        tags.push(s.to_owned());
    }
    Ok(tags)
}

pub(crate) fn parse_proposal_call(
    kind: ProposalKind,
    args: &Value,
    forbidden_secrets: &[String],
) -> Result<ParsedProposalCall, BrokerError> {
    contains_forbidden_input_value(args, forbidden_secrets)?;
    let obj = require_object(args)?;
    let key = require_key(obj)?;
    let expected_version = opt_expected_version(obj)?;
    let rationale = opt_rationale(obj)?;

    let action = match kind {
        ProposalKind::UpdateItem => {
            ensure_only_keys(obj, &["key", "fields", "expectedVersion", "rationale"])?;
            let fields_obj = obj
                .get("fields")
                .and_then(Value::as_object)
                .ok_or(BrokerError::InvalidArgument("missing fields object"))?;
            if fields_obj.is_empty() {
                return Err(BrokerError::InvalidArgument("fields must not be empty"));
            }
            let mut fields = std::collections::BTreeMap::new();
            for (k, v) in fields_obj {
                if !ALLOWED_METADATA_FIELDS.contains(&k.as_str()) {
                    return Err(BrokerError::InvalidArgument("metadata field not editable"));
                }
                let s = v
                    .as_str()
                    .ok_or(BrokerError::InvalidArgument("field value must be a string"))?;
                if s.len() > 16_384 {
                    return Err(BrokerError::LimitExceeded("field value too long"));
                }
                if k == "url" {
                    let lower = s.trim_start().to_ascii_lowercase();
                    if !lower.is_empty()
                        && !lower.starts_with("https://")
                        && !lower.starts_with("http://")
                    {
                        return Err(BrokerError::InvalidArgument(
                            "url field must use http or https scheme",
                        ));
                    }
                }
                fields.insert(k.clone(), s.to_owned());
            }
            ProposalAction::UpdateItem { fields }
        }
        ProposalKind::AddTags => {
            ensure_only_keys(obj, &["key", "tags", "expectedVersion", "rationale"])?;
            ProposalAction::AddTags {
                tags: parse_tags(obj)?,
            }
        }
        ProposalKind::RemoveTags => {
            ensure_only_keys(obj, &["key", "tags", "expectedVersion", "rationale"])?;
            ProposalAction::RemoveTags {
                tags: parse_tags(obj)?,
            }
        }
        ProposalKind::CreateAnnotation => {
            ensure_only_keys(
                obj,
                &[
                    "key",
                    "page",
                    "annotationType",
                    "text",
                    "comment",
                    "color",
                    "expectedVersion",
                    "rationale",
                ],
            )?;
            let page = opt_u64(obj, "page", MAX_PDF_PAGE as u64)?
                .ok_or(BrokerError::InvalidArgument("missing page"))? as u32;
            if page == 0 {
                return Err(BrokerError::InvalidArgument("page must be >= 1"));
            }
            let annotation_type = obj
                .get("annotationType")
                .and_then(Value::as_str)
                .ok_or(BrokerError::InvalidArgument("missing annotationType"))?;
            if !matches!(annotation_type, "highlight" | "underline" | "note") {
                return Err(BrokerError::InvalidArgument("unsupported annotationType"));
            }
            let text = match obj.get("text") {
                None => None,
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or(BrokerError::InvalidArgument("text must be a string"))?;
                    if s.len() > MAX_NOTE_BYTES {
                        return Err(BrokerError::LimitExceeded("annotation text too long"));
                    }
                    Some(s.to_owned())
                }
            };
            let comment = match obj.get("comment") {
                None => None,
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or(BrokerError::InvalidArgument("comment must be a string"))?;
                    if s.len() > MAX_NOTE_BYTES {
                        return Err(BrokerError::LimitExceeded("annotation comment too long"));
                    }
                    Some(s.to_owned())
                }
            };
            let color = match obj.get("color") {
                None => None,
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or(BrokerError::InvalidArgument("color must be a string"))?;
                    if s.len() > 32 {
                        return Err(BrokerError::InvalidArgument("color too long"));
                    }
                    Some(s.to_owned())
                }
            };
            ProposalAction::CreateAnnotation {
                page,
                annotation_type: annotation_type.to_owned(),
                text,
                comment,
                color,
            }
        }
        ProposalKind::AddNote => {
            ensure_only_keys(obj, &["key", "body", "expectedVersion", "rationale"])?;
            let body = obj
                .get("body")
                .and_then(Value::as_str)
                .ok_or(BrokerError::InvalidArgument("missing body"))?;
            if body.trim().is_empty() {
                return Err(BrokerError::InvalidArgument("note body must not be empty"));
            }
            if body.len() > MAX_NOTE_BYTES {
                return Err(BrokerError::LimitExceeded("note body too long"));
            }
            ProposalAction::AddNote {
                body: body.to_owned(),
            }
        }
    };

    // Helper ensures AttachmentKey syntax matches as well.
    let _ = AttachmentKey::new(&key)?;

    Ok(ParsedProposalCall {
        key,
        action,
        expected_version,
        rationale,
    })
}
