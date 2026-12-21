//! MCP tool definitions and execution over `SqlBackend` (`core/src/mcp/server.ts`).
//!
//! Pure Rust and `wasm32-unknown-unknown` compatible. Optional host capabilities
//! (filesystem checks, attachment base directory, bibliography formatting, plugin tools)
//! are injected via [`McpOptions`].

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use zn_db::db::annotations::get_annotations;
use zn_db::db::attachments::{
    file_exists_with, get_attachment_with_base, pick_primary, resolve_stored_path_with_base,
};
use zn_db::db::collections::{
    CreateCollectionOptions, add_items_to_collection, create_collection, list_collections,
    remove_items_from_collection,
};
use zn_db::db::items::{ListOptions, get_item_detail_with, list_items, patch_item};
use zn_db::db::libraries::{USER_LIBRARY, list_libraries, resolve_library};
use zn_db::db::tags::{add_tags, remove_tags};
use zn_base::error::{CoreError, CoreResult};
use crate::mcp::plugin_tools::{
    PluginToolProvider, expose_tools, get_plugin_tool_provider, run_plugin_tool,
};
use zn_search::search::fts::{SearchOpts, index_item, search_items};
use zn_search::search::query::strip_html;
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};

pub const MAX_LIMIT: i64 = 100;
pub const DEFAULT_LIMIT: i64 = 20;
pub const DEFAULT_TEXT_CHARS: usize = 20_000;
pub const MAX_TEXT_CHARS: usize = 100_000;

pub const SERVER_NAME: &str = "zotero-next";
pub const SERVER_VERSION: &str = "0.1.0";
pub const SERVER_INSTRUCTIONS: &str = concat!(
    "Search and manage a local Zotero-style reference library. Start with search_library (full text + metadata) or list_items, ",
    "then get_item for details, get_fulltext to read a paper's text, and get_file_path for the PDF on disk. ",
    "Item keys are 8-character strings. Results are paginated; use offset to page. ",
    "Tools act on My Library unless you pass library (an id from list_libraries) to work in a group library; some groups are read-only."
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    pub read_only_hint: bool,
    pub destructive_hint: bool,
    pub idempotent_hint: bool,
    pub open_world_hint: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDef {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub description: String,
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    pub annotations: ToolAnnotations,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolContent {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub text: String,
    #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

impl ToolContent {
    pub fn text(s: impl Into<String>) -> Self {
        Self {
            kind: "text".to_owned(),
            text: s.into(),
            mime_type: None,
            data: None,
        }
    }

    pub fn image(mime_type: impl Into<String>, data_base64: impl Into<String>) -> Self {
        Self {
            kind: "image".to_owned(),
            text: String::new(),
            mime_type: Some(mime_type.into()),
            data: Some(data_base64.into()),
        }
    }
}

impl Serialize for ToolContent {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        // Always emit `text` for text blocks (even when empty ""), omitting it only for
        // non-text blocks such as images that carry binary `data` and an empty placeholder `text`.
        let include_text = !(self.text.is_empty() && self.data.is_some());
        let len = 1
            + usize::from(include_text)
            + usize::from(self.mime_type.is_some())
            + usize::from(self.data.is_some());
        let mut map = serializer.serialize_map(Some(len))?;
        map.serialize_entry("type", &self.kind)?;
        if include_text {
            map.serialize_entry("text", &self.text)?;
        }
        if let Some(ref mime) = self.mime_type {
            map.serialize_entry("mimeType", mime)?;
        }
        if let Some(ref data) = self.data {
            map.serialize_entry("data", data)?;
        }
        map.end()
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    pub content: Vec<ToolContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

impl ToolResult {
    pub fn text(s: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::text(s)],
            is_error: None,
            structured_content: None,
            meta: None,
        }
    }

    pub fn json_value(v: &Value) -> Self {
        Self::text(json_pretty_1(v))
    }

    pub fn fail(message: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::text(message)],
            is_error: Some(true),
            structured_content: None,
            meta: None,
        }
    }
}

/// Serialize JSON with 1-space indentation, matching `JSON.stringify(v, null, 1)` in TypeScript.
pub fn json_pretty_1(v: &Value) -> String {
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    if v.serialize(&mut ser).is_ok() {
        String::from_utf8(buf).unwrap_or_else(|_| "{}".to_owned())
    } else {
        "{}".to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BibliographyRequest {
    pub keys: Vec<String>,
    pub style: Option<String>,
    pub format: String,
    pub mode: Option<String>,
}

/// What every host that has no formatter answers (also the default for the optional methods).
const CITE_NOT_CONFIGURED: &str = "bibliography formatting is not configured in this host";
/// Default error for universal citation/document/refresh tools when no desktop/stdio runtime is attached.
const CITE_RUNTIME_REQUIRED: &str = "citation tool requires Zinc desktop/stdio citation runtime";

/// Most clusters one `format_document` call may carry.
const MAX_DOCUMENT_CLUSTERS: usize = 2000;
/// Most items one citation cluster may carry.
const MAX_CLUSTER_ITEMS: usize = 50;
/// Most uncited keys one `format_document` call may carry.
const MAX_UNCITED_KEYS: usize = 2000;

/// One cited item inside a [`DocumentCluster`] (the fields of a CSL citation item).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentCitationItem {
    /// Item key as the library knows it. A child (attachment, annotation) key cites its parent item.
    pub key: String,
    /// Page, chapter or similar position inside the work (`"12"`).
    pub locator: Option<String>,
    /// What the locator counts (`"page"`, `"chapter"`); the style's default (page) when absent.
    pub label: Option<String>,
    /// Text printed before this item in the citation (`"see "`).
    pub prefix: Option<String>,
    /// Text printed after this item in the citation.
    pub suffix: Option<String>,
    /// Leave the author out of the citation ("(2020)").
    pub suppress_author: bool,
    /// Print only the author ("Smith").
    pub author_only: bool,
}

/// One citation in the text (a Word citation field): one or more items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentCluster {
    /// Unique id. The tool fills `c0`, `c1`, ... (by position) for clusters that give none.
    pub id: String,
    /// Footnote number for note styles. `None` numbers the clusters 1, 2, 3, ... in order.
    pub note_index: Option<u32>,
    pub items: Vec<DocumentCitationItem>,
}

/// Arguments of `format_document`, already checked: at least one cluster, unique cluster ids,
/// `format` is `"text"` or `"html"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRequest {
    /// zotero.org style id; `None` means the host's default (Quick Copy) style.
    pub style: Option<String>,
    pub format: String,
    /// Citations in document order.
    pub clusters: Vec<DocumentCluster>,
    /// Items listed in the bibliography without being cited.
    pub uncited: Vec<String>,
    /// Whether to return the reference list.
    pub bibliography: bool,
}

/// The formatted text of one cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentCitation {
    pub id: String,
    pub text: String,
}

/// One reference-list entry: the item keys it shows (several for a collapsed entry) and its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentBibliographyEntry {
    pub keys: Vec<String>,
    pub text: String,
}

/// Result of `format_document`; serialized as the tool's JSON answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentFormatted {
    /// Citation engine that did the work (`"citeproc-rs"`, `"citeproc-js"`, `"hayagriva"`).
    pub engine: String,
    /// The style actually used (the default style when the request named none).
    pub style: String,
    pub format: String,
    /// One entry per cluster, in document order.
    pub citations: Vec<DocumentCitation>,
    /// The whole reference list; absent when it was not asked for or the style has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bibliography: Option<String>,
    /// The same reference list entry by entry, when the engine reports entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bibliography_entries: Option<Vec<DocumentBibliographyEntry>>,
}

/// One item inside a [`CiteClusterRequest`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiteClusterItemInput {
    /// Zotero item key or Better BibTeX citekey.
    pub key_or_citekey: String,
    pub locator: Option<String>,
    pub label: Option<String>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub suppress_author: bool,
    pub author_only: bool,
}

/// Request for `cite_cluster`: format one citation cluster for any destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiteClusterRequest {
    pub items: Vec<CiteClusterItemInput>,
    /// `"formatted" | "pandoc" | "latex" | "scannable" | "bibliography"`
    pub format: String,
    pub style: Option<String>,
    pub locale: Option<String>,
    pub latex_command: Option<String>,
}

/// Result of `cite_cluster`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiteClusterFormatted {
    pub format: String,
    pub style: String,
    pub plain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zn_cite_href: Option<String>,
}

/// Request for `scan_document_citations`: scan and format citations in a file or inline text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanDocumentRequest {
    pub input_path: Option<String>,
    pub output_path: Option<String>,
    pub content: Option<String>,
    pub kind: Option<String>,
    pub style: Option<String>,
    pub locale: Option<String>,
    pub include_bibliography: bool,
    pub in_place: bool,
    pub dry_run: bool,
}

/// Result of `scan_document_citations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanDocumentToolResult {
    pub kind: String,
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_text: Option<String>,
    pub total_clusters: usize,
    pub matched_clusters: usize,
    pub partial_clusters: usize,
    pub unmatched_markers: Vec<String>,
    pub bibliography_inserted: bool,
}

/// Request for `refresh_rich_citations`: refresh `#zn-cite:v1:` anchors and inline markers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshRichRequest {
    pub plain: Option<String>,
    pub html: Option<String>,
    pub style: Option<String>,
    pub locale: Option<String>,
    pub include_bibliography: bool,
}

/// Result of `refresh_rich_citations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshRichFormatted {
    pub plain: String,
    pub html: String,
    pub citations_found: usize,
    pub unique_items: usize,
    pub unresolved: Vec<String>,
    pub bibliography_updated: bool,
}

/// Optional host hook for `format_bibliography`, `format_document`, `cite_cluster`,
/// `scan_document_citations`, and `refresh_rich_citations`.
pub trait BibliographyFormatter {
    fn format(&self, db: &dyn SqlBackend, req: &BibliographyRequest) -> CoreResult<String>;

    /// Format a whole document (`format_document`). Hosts that cannot do it keep this default,
    /// which gives the same answer as a host with no formatter at all.
    fn format_document(
        &self,
        _db: &dyn SqlBackend,
        _req: &DocumentRequest,
    ) -> CoreResult<DocumentFormatted> {
        Err(CoreError::http(501, CITE_NOT_CONFIGURED))
    }

    /// Format one citation cluster for any destination (`cite_cluster`).
    fn cite_cluster(
        &self,
        _db: &dyn SqlBackend,
        _req: &CiteClusterRequest,
    ) -> CoreResult<CiteClusterFormatted> {
        Err(CoreError::InvalidInput(CITE_RUNTIME_REQUIRED.into()))
    }

    /// Surgically scan and format citations in a document file or inline text (`scan_document_citations`).
    fn scan_document(
        &self,
        _db: &dyn SqlBackend,
        _req: &ScanDocumentRequest,
    ) -> CoreResult<ScanDocumentToolResult> {
        Err(CoreError::InvalidInput(CITE_RUNTIME_REQUIRED.into()))
    }

    /// Refresh `#zn-cite:v1:` anchors and inline citation markers in rich HTML or plain text
    /// (`refresh_rich_citations`).
    fn refresh_rich_citations(
        &self,
        _db: &dyn SqlBackend,
        _req: &RefreshRichRequest,
    ) -> CoreResult<RefreshRichFormatted> {
        Err(CoreError::InvalidInput(CITE_RUNTIME_REQUIRED.into()))
    }
}

/// Options injected when creating / invoking the MCP server tools.
#[derive(Default)]
pub struct McpOptions<'a> {
    /// Base directory for resolving `attachments:<rel>` paths.
    pub base_dir: Option<String>,
    /// Optional portable filesystem backend (falls back to native `file_exists` on non-wasm32).
    pub fs: Option<&'a dyn FsBackend>,
    /// Optional bibliography formatter (`format_bibliography`).
    pub cite: Option<&'a dyn BibliographyFormatter>,
    /// Optional explicit plugin tool provider. If `None`, `use_global_plugin_tools` controls
    /// whether the process-wide provider from `plugin_tools::get_plugin_tool_provider()` is consulted.
    pub plugin_tools: Option<&'a dyn PluginToolProvider>,
    /// Whether to consult the global plugin tool provider when `plugin_tools` is `None`.
    pub use_global_plugin_tools: bool,
    /// Timeout in milliseconds for plugin tool calls (used by hosts that enforce async timeouts).
    pub call_timeout_ms: Option<u64>,
}

impl<'a> McpOptions<'a> {
    pub fn with_global_plugins() -> Self {
        Self {
            use_global_plugin_tools: true,
            ..Default::default()
        }
    }
}

pub(crate) fn read_only_hints() -> ToolAnnotations {
    ToolAnnotations {
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: false,
    }
}

pub(crate) fn write_hints(destructive: bool, idempotent: bool) -> ToolAnnotations {
    ToolAnnotations {
        read_only_hint: false,
        destructive_hint: destructive,
        idempotent_hint: idempotent,
        open_world_hint: false,
    }
}

/// Names of all 25 built-in library tools.
pub const BUILTIN_TOOL_NAMES: &[&str] = &[
    "list_libraries",
    "search_library",
    "list_items",
    "get_item",
    "get_fulltext",
    "get_annotations",
    "list_collections",
    "create_collection",
    "add_to_collection",
    "remove_from_collection",
    "add_tags",
    "remove_tags",
    "update_item",
    "trash_item",
    "restore_item",
    "get_file_path",
    "format_bibliography",
    "format_document",
    "cite_cluster",
    "scan_document_citations",
    "refresh_rich_citations",
    "pdf_inspect",
    "pdf_render_page",
    "pdf_annotate",
    "pdf_edit",
];

/// Return the 25 built-in MCP tool definitions with their exact JSON Schemas and annotations.
pub fn builtin_tool_defs() -> Vec<ToolDef> {
    let library_schema = json!({
        "type": "integer",
        "minimum": 1,
        "description": "Library id from list_libraries; omit for My Library"
    });
    let limit_schema = json!({
        "type": "integer",
        "minimum": 1,
        "maximum": MAX_LIMIT,
        "description": format!("Page size, 1-{MAX_LIMIT} (default {DEFAULT_LIMIT})")
    });
    let offset_schema = json!({
        "type": "integer",
        "minimum": 0,
        "description": "Number of results to skip (for paging)"
    });
    let key_schema = json!({
        "type": "string",
        "minLength": 1,
        "description": "8-character Zotero item key"
    });

    let mut defs = vec![
        ToolDef {
            name: "list_libraries".into(),
            title: Some("List libraries".into()),
            description: "My Library and the group libraries synced from zotero.org, with their ids (pass an id as library to other tools), whether this user can edit them and how many changes await pushing.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "search_library".into(),
            title: Some("Search library".into()),
            description: concat!(
                "Full-text search across item metadata (title, authors, abstract, journal, tags), child notes, and the extracted full text of attached PDFs. ",
                "Words are AND-ed; use \"double quotes\" for an exact phrase and a trailing * for a prefix match. Results are ranked by relevance. ",
                "Returns key, title, creators, year, a snippet with matches in **bold**, and matchedIn (which of metadata/notes/fulltext matched). ",
                "Use get_item with a key for details."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Search words, e.g. normothermic machine perfusion"
                    },
                    "library": library_schema,
                    "limit": limit_schema,
                    "offset": offset_schema
                },
                "required": ["query"]
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "list_items".into(),
            title: Some("List items".into()),
            description: concat!(
                "List top-level library items (not attachments or notes), optionally filtered. This is a browse tool, not full-text search: ",
                "q only matches title, creators and year. Combine collection (collection key from list_collections), tag (exact tag), ",
                "unfiled (items in no collection) or trash (items in the trash). Returns total and one page of items."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "library": library_schema,
                    "collection": { "type": "string", "description": "Collection key" },
                    "tag": { "type": "string", "description": "Exact tag name" },
                    "unfiled": { "type": "boolean", "description": "Only items that are in no collection" },
                    "trash": { "type": "boolean", "description": "List trashed items instead of live ones" },
                    "q": { "type": "string", "description": "Words that must appear in title, creators or year" },
                    "sort": { "type": "string", "enum": ["title", "creator", "year", "dateAdded"], "description": "Sort field (default dateAdded)" },
                    "dir": { "type": "string", "enum": ["asc", "desc"], "description": "Sort direction (default desc)" },
                    "limit": limit_schema,
                    "offset": offset_schema
                }
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "get_item".into(),
            title: Some("Get item".into()),
            description: concat!(
                "Full details of one item: metadata fields (title, creators, date, DOI, abstract, ...), tags, the names of the collections it is in, ",
                "and its children. Attachments list contentType, absolute local file path, hasFile and annotationCount; notes are returned as plain text. ",
                "Use the attachment key with get_fulltext, get_annotations or get_file_path."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": key_schema
                },
                "required": ["key"]
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "get_fulltext".into(),
            title: Some("Get full text".into()),
            description: concat!(
                "Read the extracted text of a paper. Pass an attachment key, or a parent item key to use its best attachment that has indexed text. ",
                "Long texts are paged: the result says how many characters exist in total and the offset to pass next. ",
                "If no text is indexed the tool says so; then use get_file_path and read the file directly."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Attachment key, or parent item key"
                    },
                    "maxChars": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TEXT_CHARS,
                        "description": format!("Characters to return (default {DEFAULT_TEXT_CHARS}, max {MAX_TEXT_CHARS})")
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Character offset to start from"
                    }
                },
                "required": ["key"]
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "get_annotations".into(),
            title: Some("Get annotations".into()),
            description: concat!(
                "Highlights, underlines and notes made in the reader. Pass an attachment key, or a parent item key to get the annotations of all its attachments. ",
                "Each annotation has type, highlighted text, the reader's comment, page label and colour, in reading order."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Attachment key, or parent item key"
                    }
                },
                "required": ["key"]
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "list_collections".into(),
            title: Some("List collections".into()),
            description: concat!(
                "All collections as a nested tree with keys, names and item counts (top-level items directly in each collection, not subcollections). ",
                "Use the keys with list_items, add_to_collection and create_collection."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "library": library_schema
                }
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "create_collection".into(),
            title: Some("Create collection".into()),
            description: "Create a new collection, optionally nested under parentKey. Returns the new collection with its key.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "minLength": 1, "description": "Collection name" },
                    "parentKey": { "type": "string", "description": "Key of the parent collection; omit for top level" },
                    "library": library_schema
                },
                "required": ["name"]
            }),
            output_schema: None,
            annotations: write_hints(false, false),
        },
        ToolDef {
            name: "add_to_collection".into(),
            title: Some("Add to collection".into()),
            description: "Add items to a collection (they stay in their other collections). Items already in it are left alone.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "collectionKey": { "type": "string", "minLength": 1 },
                    "itemKeys": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1 },
                        "minItems": 1,
                        "maxItems": 500,
                        "description": "Keys of top-level items"
                    }
                },
                "required": ["collectionKey", "itemKeys"]
            }),
            output_schema: None,
            annotations: write_hints(false, true),
        },
        ToolDef {
            name: "remove_from_collection".into(),
            title: Some("Remove from collection".into()),
            description: "Remove items from a collection. The items themselves are not deleted and stay in the library.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "collectionKey": { "type": "string", "minLength": 1 },
                    "itemKeys": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1 },
                        "minItems": 1,
                        "maxItems": 500
                    }
                },
                "required": ["collectionKey", "itemKeys"]
            }),
            output_schema: None,
            annotations: write_hints(false, true),
        },
        ToolDef {
            name: "add_tags".into(),
            title: Some("Add tags".into()),
            description: "Add tags to an item. Existing tags are kept; duplicates are ignored. Search is re-indexed.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "itemKey": key_schema,
                    "tags": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1 },
                        "minItems": 1,
                        "maxItems": 100
                    }
                },
                "required": ["itemKey", "tags"]
            }),
            output_schema: None,
            annotations: write_hints(false, true),
        },
        ToolDef {
            name: "remove_tags".into(),
            title: Some("Remove tags".into()),
            description: "Remove the named tags from an item. Tags the item does not have are ignored. Search is re-indexed.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "itemKey": key_schema,
                    "tags": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1 },
                        "minItems": 1,
                        "maxItems": 100
                    }
                },
                "required": ["itemKey", "tags"]
            }),
            output_schema: None,
            annotations: write_hints(false, true),
        },
        ToolDef {
            name: "update_item".into(),
            title: Some("Update item".into()),
            description: concat!(
                "Edit metadata fields of an item (PATCH semantics: only the fields you pass change). Use Zotero field names, e.g. ",
                "title, date, DOI, abstractNote, publicationTitle, volume, pages, url, extra, creators (full replacement array of ",
                "{creatorType, firstName, lastName}). Set a field to \"\" to clear it. key, itemType, tags, collections and trash ",
                "state cannot be changed here (use the dedicated tools). Search is re-indexed."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": key_schema,
                    "fields": {
                        "type": "object",
                        "additionalProperties": true,
                        "description": "Field names and new values"
                    }
                },
                "required": ["key", "fields"]
            }),
            output_schema: None,
            annotations: write_hints(true, true),
        },
        ToolDef {
            name: "trash_item".into(),
            title: Some("Trash item".into()),
            description: "Move an item to the trash. It disappears from search and listings but is recoverable with restore_item.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": key_schema
                },
                "required": ["key"]
            }),
            output_schema: None,
            annotations: write_hints(true, true),
        },
        ToolDef {
            name: "restore_item".into(),
            title: Some("Restore item".into()),
            description: "Restore an item from the trash.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": key_schema
                },
                "required": ["key"]
            }),
            output_schema: None,
            annotations: write_hints(false, true),
        },
        ToolDef {
            name: "get_file_path".into(),
            title: Some("Get file path".into()),
            description: concat!(
                "Absolute path on disk of an attachment file, so you can read it directly. Pass an attachment key, or a parent item key to get ",
                "its best file (PDF first, then EPUB, then HTML snapshot). Says clearly if the file is missing."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Attachment key, or parent item key"
                    }
                },
                "required": ["key"]
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "format_bibliography".into(),
            title: Some("Format bibliography".into()),
            description: concat!(
                "Format items as a bibliography (or in-text citation) in any CSL citation style (default: the user's Quick Copy style, ",
                "initially Vancouver). Styles are downloaded from zotero.org on first use; pass the style id such as 'apa', 'nature', ",
                "'the-lancet', 'harvard-cite-them-right'. Returns plain text by default."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "keys": {
                        "type": "array",
                        "items": key_schema,
                        "minItems": 1,
                        "maxItems": 500,
                        "description": "Item keys, in the order they should appear"
                    },
                    "style": { "type": "string", "description": "zotero.org style id (default: Quick Copy style)" },
                    "format": { "type": "string", "enum": ["text", "html", "rtf"], "description": "Output format (default text)" },
                    "mode": { "type": "string", "enum": ["bibliography", "citation"], "description": "bibliography (default) or one in-text citation for all items" }
                },
                "required": ["keys"]
            }),
            output_schema: None,
            // Can download a missing style from zotero.org and save it in the user's styles folder.
            annotations: ToolAnnotations {
                read_only_hint: false,
                destructive_hint: false,
                idempotent_hint: true,
                open_world_hint: true,
            },
        },
        ToolDef {
            name: "format_document".into(),
            title: Some("Format document".into()),
            description: concat!(
                "Format a whole document the way Zotero's Word plugin does: every citation in order, with page numbers, prefixes and suffixes, ",
                "'Ibid.' and footnote numbers, and '2020a' / '2020b' endings when authors and years repeat, plus the reference list. ",
                "Unlike format_bibliography, which formats a list of items on its own, the result depends on the order of the clusters, so ",
                "send them in document order. A cluster is one citation in the text; it can cite several items. ",
                "Uses the citation engine chosen in Zinc's Settings and the Quick Copy style unless you pass a style id such as 'apa' or 'nature' ",
                "(styles are downloaded from zotero.org on first use). Returns JSON with the text of each citation and the reference list."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "style": { "type": "string", "description": "zotero.org style id (default: Quick Copy style)" },
                    "format": { "type": "string", "enum": ["text", "html"], "description": "Output format (default text)" },
                    "clusters": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_DOCUMENT_CLUSTERS,
                        "description": "Citations in document order. Each cluster is one citation in the text.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string", "description": "Your own id for this citation, unique in the document (default: c0, c1, ... by position)" },
                                "note_index": { "type": "integer", "minimum": 1, "description": "Footnote number, for note styles (default: 1, 2, 3, ... in order)" },
                                "items": {
                                    "type": "array",
                                    "minItems": 1,
                                    "maxItems": MAX_CLUSTER_ITEMS,
                                    "description": "The works this citation cites, in the order they should print",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "key": key_schema,
                                            "locator": { "type": "string", "description": "Position in the work, such as a page number ('12')" },
                                            "label": { "type": "string", "description": "What the locator counts: 'page' (default), 'chapter', 'section', ..." },
                                            "prefix": { "type": "string", "description": "Text before this item in the citation, such as 'see '" },
                                            "suffix": { "type": "string", "description": "Text after this item in the citation" },
                                            "suppress_author": { "type": "boolean", "description": "Leave the author out, as in 'Smith argues (2020)'" },
                                            "author_only": { "type": "boolean", "description": "Print only the author" }
                                        },
                                        "required": ["key"]
                                    }
                                }
                            },
                            "required": ["items"]
                        }
                    },
                    "uncited": {
                        "type": "array",
                        "items": key_schema,
                        "maxItems": MAX_UNCITED_KEYS,
                        "description": "Items to list in the reference list without citing them"
                    },
                    "bibliography": { "type": "boolean", "description": "Also return the reference list (default true)" }
                },
                "required": ["clusters"]
            }),
            output_schema: None,
            // Can download a missing style from zotero.org and save it in the user's styles folder.
            annotations: ToolAnnotations {
                read_only_hint: false,
                destructive_hint: false,
                idempotent_hint: true,
                open_world_hint: true,
            },
        },
        ToolDef {
            name: "cite_cluster".into(),
            title: Some("Cite cluster".into()),
            description: concat!(
                "Format one citation cluster for any destination: rich HTML with embedded #zn-cite:v1: ",
                "live refresh anchors (for Word, LibreOffice, Google Docs, Notion, email), clean plain text, ",
                "Pandoc ([@key]), LaTeX (\\cite{key}), Scannable ({Author, Year #key}), or bibliography entry."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "items": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_CLUSTER_ITEMS,
                        "description": "Works in this citation cluster (accepts item keys or Better BibTeX citekeys)",
                        "items": {
                            "type": "object",
                            "properties": {
                                "key": { "type": "string", "minLength": 1, "description": "Zotero item key or Better BibTeX citekey (aliases: id, citekey)" },
                                "id": { "type": "string", "minLength": 1, "description": "Alias for key" },
                                "citekey": { "type": "string", "minLength": 1, "description": "Alias for key" },
                                "locator": { "type": "string", "description": "Position in the work, such as a page number ('12')" },
                                "label": { "type": "string", "description": "What the locator counts: 'page' (default), 'chapter', 'section', ..." },
                                "prefix": { "type": "string", "description": "Text before this item in the citation, such as 'see '" },
                                "suffix": { "type": "string", "description": "Text after this item in the citation" },
                                "suppress_author": { "type": "boolean", "description": "Leave the author out of the citation" },
                                "author_only": { "type": "boolean", "description": "Print only the author" }
                            }
                        }
                    },
                    "format": {
                        "type": "string",
                        "enum": ["formatted", "pandoc", "latex", "scannable", "bibliography"],
                        "description": "Output destination format (default formatted)"
                    },
                    "style": { "type": "string", "description": "CSL style id (default: Quick Copy style)" },
                    "locale": { "type": "string", "description": "Optional CSL locale such as 'en-US' or 'en-GB'" },
                    "latex_command": { "type": "string", "description": "LaTeX cite command for latex format (default \\cite)" }
                },
                "required": ["items"]
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
        ToolDef {
            name: "scan_document_citations".into(),
            title: Some("Scan document citations".into()),
            description: concat!(
                "Surgically scan and format citations and bibliography in a local .docx, .odt, .rtf, .md, or .txt file ",
                "(or inline Markdown/RTF text) using citeproc-rs, preserving Word/LibreOffice Track Changes, tables, ",
                "figures, and comments while embedding re-scannable native <w:sdt> / ODT bookmarks."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "input_path": { "type": "string", "description": "Path to a local .docx, .odt, .rtf, .md, or .txt file" },
                    "output_path": { "type": "string", "description": "Optional destination in the same folder and of the same kind as input_path; it must not exist yet (defaults to the first free name: <stem> (cited).<ext>, <stem> (cited 2).<ext>, and so on)" },
                    "content": { "type": "string", "description": "Inline Markdown or RTF text when input_path is omitted" },
                    "kind": {
                        "type": "string",
                        "enum": ["docx", "odt", "rtf", "markdown"],
                        "description": "Optional explicit document kind override"
                    },
                    "style": { "type": "string", "description": "CSL style id (default: Quick Copy style)" },
                    "locale": { "type": "string", "description": "Optional CSL locale such as 'en-US' or 'en-GB'" },
                    "include_bibliography": { "type": "boolean", "description": "Insert or update the bibliography (default true)" },
                    "in_place": { "type": "boolean", "description": "Overwrite input_path atomically if no Word/LibreOffice lock file exists (default false)" },
                    "dry_run": { "type": "boolean", "description": "Preview citation matches without writing any output file (default false)" }
                }
            }),
            output_schema: None,
            annotations: write_hints(false, true),
        },
        ToolDef {
            name: "refresh_rich_citations".into(),
            title: Some("Refresh rich citations".into()),
            description: concat!(
                "Refresh, renumber, disambiguate, or restyle #zn-cite:v1: anchors and inline citation markers ",
                "([@key], {Author, Year}) in rich HTML or plain text (e.g. Google Docs, Word, Notion, Gmail) ",
                "and update or append the bibliography."
            ).into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "plain": { "type": "string", "description": "Plain text containing inline citation markers" },
                    "html": { "type": "string", "description": "Rich HTML containing #zn-cite:v1: anchors or inline markers" },
                    "style": { "type": "string", "description": "CSL style id (default: Quick Copy style)" },
                    "locale": { "type": "string", "description": "Optional CSL locale such as 'en-US' or 'en-GB'" },
                    "include_bibliography": { "type": "boolean", "description": "Update or append the bibliography (default true)" }
                }
            }),
            output_schema: None,
            annotations: read_only_hints(),
        },
    ];
    defs.extend(crate::mcp::pdf_tools::pdf_tool_defs());
    defs
}

/// List built-in tools plus any currently exposed plugin tools.
pub fn list_all_tools(opts: &McpOptions<'_>) -> Vec<ToolDef> {
    let mut tools = builtin_tool_defs();
    let global = if opts.plugin_tools.is_none() && opts.use_global_plugin_tools {
        get_plugin_tool_provider()
    } else {
        None
    };
    let provider: Option<&dyn PluginToolProvider> = opts
        .plugin_tools
        .or_else(|| global.as_deref().map(|p| p as &dyn PluginToolProvider));
    if let Some(p) = provider
        && let Ok(sources) = p.list()
    {
        let exposed = expose_tools(&sources, BUILTIN_TOOL_NAMES);
        for t in exposed.tools {
            tools.push(ToolDef {
                name: t.name,
                title: None,
                description: t.description,
                input_schema: t.input_schema,
                output_schema: t.output_schema,
                annotations: t.annotations,
            });
        }
    }
    tools
}

/// Call either a built-in library tool or an exposed plugin tool.
pub fn call_any_tool(
    db: &dyn SqlBackend,
    name: &str,
    args: &Value,
    opts: &McpOptions<'_>,
) -> ToolResult {
    if BUILTIN_TOOL_NAMES.contains(&name) {
        return call_builtin_tool(db, name, args, opts);
    }
    let global = if opts.plugin_tools.is_none() && opts.use_global_plugin_tools {
        get_plugin_tool_provider()
    } else {
        None
    };
    let provider: Option<&dyn PluginToolProvider> = opts
        .plugin_tools
        .or_else(|| global.as_deref().map(|p| p as &dyn PluginToolProvider));
    if let Some(p) = provider
        && let Ok(sources) = p.list()
    {
        let exposed = expose_tools(&sources, BUILTIN_TOOL_NAMES);
        if let Some(tool) = exposed.tools.into_iter().find(|t| t.name == name) {
            return run_plugin_tool(p, &tool, args);
        }
    }
    ToolResult::fail(format!("Tool {name} not found"))
}

/// Call one of the 25 built-in library tools.
pub fn call_builtin_tool(
    db: &dyn SqlBackend,
    name: &str,
    args: &Value,
    opts: &McpOptions<'_>,
) -> ToolResult {
    let coerced;
    let effective_args = if matches!(args, Value::Object(_))
        && let Some(def) = builtin_tool_defs().into_iter().find(|d| d.name == name)
    {
        coerced = crate::mcp::pdf_tools::coerce_args_by_schema(args, &def.input_schema);
        &coerced
    } else {
        args
    };
    let empty = Map::new();
    let obj = match effective_args {
        Value::Object(m) => m,
        Value::Null => &empty,
        _ => return ToolResult::fail("arguments must be an object"),
    };
    match dispatch_builtin(db, name, obj, opts) {
        Ok(res) => res,
        Err(e) => ToolResult::fail(error_message(&e)),
    }
}

/// The document kind of a file the citation scan reads or writes, by its extension.
fn scan_file_kind(path: &str) -> CoreResult<&'static str> {
    let file = std::path::Path::new(path);
    let extension = file
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let kind = match extension.as_deref() {
        Some("docx") => Some("docx"),
        Some("odt") => Some("odt"),
        Some("rtf") => Some("rtf"),
        Some("md" | "markdown" | "txt") => Some("markdown"),
        _ => None,
    };
    // On Windows `name:stream` addresses a hidden stream of another file.
    let stream = file
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains(':'));
    kind.filter(|_| !stream).ok_or_else(|| {
        CoreError::InvalidInput(format!(
            "{path}: only .docx, .odt, .rtf, .md and .txt files can be scanned or written"
        ))
    })
}

/// The files a citation scan may touch. The caller may be an assistant that has just read
/// untrusted text, so it can only write a document of the input's kind next to the input.
fn check_scan_paths(
    input: Option<&str>,
    output: Option<&str>,
    kind: Option<&str>,
    in_place: bool,
) -> CoreResult<()> {
    let refuse = |why: &str| Err(CoreError::InvalidInput(why.to_owned()));
    let Some(input) = input else {
        return match output {
            Some(_) => refuse("output_path requires input_path; without it the text is returned"),
            None => Ok(()),
        };
    };
    let input_kind = scan_file_kind(input)?;
    if kind.is_some_and(|kind| kind != input_kind) {
        return refuse("kind does not match the extension of input_path");
    }
    if let Some(output) = output {
        if scan_file_kind(output)? != input_kind {
            return refuse("output_path must be the same kind of document as input_path");
        }
        if std::path::Path::new(output).parent() != std::path::Path::new(input).parent() {
            return refuse("output_path must be in the same folder as input_path");
        }
        if in_place && std::path::Path::new(output) != std::path::Path::new(input) {
            return refuse("in_place rewrites input_path; leave output_path out");
        }
    }
    Ok(())
}

fn error_message(e: &CoreError) -> String {
    match e {
        CoreError::Http { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------- helpers

#[derive(Debug, Clone)]
pub(crate) struct AttachmentInfo {
    pub(crate) key: String,
    pub(crate) content_type: Option<String>,
    pub(crate) path: Option<String>,
    pub(crate) has_file: bool,
    pub(crate) has_text: bool,
}

pub(crate) fn check_file_exists(path: Option<&str>, opts: &McpOptions<'_>) -> bool {
    if let Some(fs) = opts.fs {
        return file_exists_with(path, fs);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        zn_db::db::attachments::file_exists(path)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        false
    }
}

fn pending_count(db: &dyn SqlBackend, library_id: i64) -> CoreResult<i64> {
    let rows = db.query_rows(
        "SELECT count(*) AS n FROM (SELECT 1 FROM sync_outbox WHERE library_id = ? GROUP BY type, key)",
        &[SqlValue::Integer(library_id)],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0))
}

fn attachments_of(
    db: &dyn SqlBackend,
    parent_key: &str,
    opts: &McpOptions<'_>,
) -> CoreResult<Vec<AttachmentInfo>> {
    let rows = db.query_rows(
        "SELECT i.key, a.content_type, a.path,
            EXISTS (SELECT 1 FROM fulltext f WHERE f.attachment_key = i.key) AS has_text
         FROM items i JOIN attachments a ON a.item_key = i.key
         WHERE i.parent_key = ? AND i.item_type = 'attachment' AND i.deleted = 0
         ORDER BY i.date_added, i.key",
        &[SqlValue::Text(parent_key.to_owned())],
    )?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let path = resolve_stored_path_with_base(r.get_str("path"), opts.base_dir.as_deref());
            let has_file = check_file_exists(path.as_deref(), opts);
            AttachmentInfo {
                key: r.get_str("key").unwrap_or("").to_owned(),
                content_type: r.get_str("content_type").map(str::to_owned),
                path,
                has_file,
                has_text: r.get_i64("has_text").unwrap_or(0) != 0,
            }
        })
        .collect())
}

fn item_type_of(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows(
        "SELECT item_type FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows
        .first()
        .and_then(|r| r.get_str("item_type").map(str::to_owned)))
}

pub(crate) fn resolve_attachments(
    db: &dyn SqlBackend,
    key: &str,
    opts: &McpOptions<'_>,
) -> CoreResult<Vec<AttachmentInfo>> {
    let Some(ty) = item_type_of(db, key)? else {
        return Err(CoreError::http(404, format!("item not found: {key}")));
    };
    if ty == "attachment" {
        let Some(a) = get_attachment_with_base(db, key, opts.base_dir.as_deref())? else {
            return Err(CoreError::http(
                404,
                format!("attachment row not found: {key}"),
            ));
        };
        let has_text = !db
            .query_rows(
                "SELECT 1 FROM fulltext WHERE attachment_key = ?",
                &[SqlValue::Text(key.to_owned())],
            )?
            .is_empty();
        let has_file = check_file_exists(a.path.as_deref(), opts);
        return Ok(vec![AttachmentInfo {
            key: key.to_owned(),
            content_type: a.content_type,
            path: a.path,
            has_file,
            has_text,
        }]);
    }
    if ty == "note" || ty == "annotation" {
        return Err(CoreError::http(
            400,
            format!("{key} is a {ty}, not an item with attachments"),
        ));
    }
    attachments_of(db, key, opts)
}

pub(crate) fn best_of<'a>(
    atts: &'a [AttachmentInfo],
    ok: impl Fn(&AttachmentInfo) -> bool,
) -> Option<&'a AttachmentInfo> {
    let cand: Vec<&AttachmentInfo> = atts.iter().filter(|a| ok(a)).collect();
    let pairs: Vec<(&str, Option<&str>)> = cand
        .iter()
        .map(|a| (a.key.as_str(), a.content_type.as_deref()))
        .collect();
    if let Some(p) = pick_primary(&pairs)
        && let Some(found) = cand.iter().find(|a| a.key == p.key)
    {
        return Some(*found);
    }
    cand.first().copied()
}

fn clip(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn clean_data(d: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in d {
        if matches!(
            k.as_str(),
            "tags" | "collections" | "relations" | "version" | "parentItem" | "deleted"
        ) {
            continue;
        }
        match v {
            Value::Null => continue,
            Value::String(s) if s.is_empty() => continue,
            Value::Array(a) if a.is_empty() => continue,
            _ => {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    let deleted = match d.get("deleted") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    };
    if deleted {
        out.insert("inTrash".into(), Value::Bool(true));
    }
    out
}

fn protected_reason(field: &str) -> Option<&'static str> {
    match field {
        "key" => Some("the item key cannot be changed"),
        "itemType" => Some("the item type cannot be changed"),
        "dateAdded" => Some("dateAdded cannot be changed"),
        "dateModified" => Some("dateModified is set automatically"),
        "parentItem" => Some("the parent cannot be changed"),
        "version" => Some("version is managed automatically"),
        "tags" => Some("use add_tags / remove_tags"),
        "collections" => Some("use add_to_collection / remove_from_collection"),
        "deleted" => Some("use trash_item / restore_item"),
        "relations" => Some("relations cannot be edited here"),
        _ => None,
    }
}

fn collection_names(db: &dyn SqlBackend) -> CoreResult<HashMap<String, String>> {
    let mut map = HashMap::new();
    for lib in list_libraries(db, false)? {
        for c in list_collections(db, lib.id)? {
            map.insert(c.key, c.name);
        }
    }
    Ok(map)
}

// ---------------------------------------------------------------- argument extractors

pub(crate) fn req_nonempty_str<'a>(obj: &'a Map<String, Value>, field: &str) -> Result<&'a str, CoreError> {
    match obj.get(field) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.as_str()),
        Some(Value::String(_)) => Err(CoreError::InvalidInput(format!(
            "{field} must be a non-empty string"
        ))),
        _ => Err(CoreError::InvalidInput(format!(
            "{field} must be a non-empty string"
        ))),
    }
}

pub(crate) fn opt_str<'a>(obj: &'a Map<String, Value>, field: &str) -> Result<Option<&'a str>, CoreError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        _ => Err(CoreError::InvalidInput(format!("{field} must be a string"))),
    }
}

pub(crate) fn opt_bool(obj: &Map<String, Value>, field: &str) -> Result<Option<bool>, CoreError> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => Err(CoreError::InvalidInput(format!(
            "{field} must be a boolean"
        ))),
    }
}

pub(crate) fn opt_int_range(
    obj: &Map<String, Value>,
    field: &str,
    min: i64,
    max: Option<i64>,
) -> Result<Option<i64>, CoreError> {
    let Some(v) = obj.get(field) else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let n = match v {
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                i
            } else if let Some(f) = num.as_f64()
                && f.is_finite()
                && f.fract() == 0.0
                && f >= i64::MIN as f64
                && f <= i64::MAX as f64
            {
                f as i64
            } else {
                return Err(CoreError::InvalidInput(format!(
                    "{field} must be an integer"
                )));
            }
        }
        _ => {
            return Err(CoreError::InvalidInput(format!(
                "{field} must be an integer"
            )));
        }
    };
    if n < min {
        return Err(CoreError::InvalidInput(format!(
            "{field} must be >= {min}"
        )));
    }
    if let Some(mx) = max
        && n > mx
    {
        return Err(CoreError::InvalidInput(format!(
            "{field} must be <= {mx}"
        )));
    }
    Ok(Some(n))
}

pub(crate) fn opt_library(db: &dyn SqlBackend, obj: &Map<String, Value>) -> CoreResult<Option<i64>> {
    match obj.get("library") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = opt_int_range(obj, "library", 1, None)?;
            if n.is_none() {
                return Ok(None);
            }
            resolve_library(db, Some(v)).map(Some)
        }
    }
}

fn req_str_array(
    obj: &Map<String, Value>,
    field: &str,
    min_items: usize,
    max_items: usize,
) -> CoreResult<Vec<String>> {
    let Some(Value::Array(arr)) = obj.get(field) else {
        return Err(CoreError::InvalidInput(format!("{field} must be an array")));
    };
    if arr.len() < min_items || arr.len() > max_items {
        return Err(CoreError::InvalidInput(format!(
            "{field} must have between {min_items} and {max_items} items"
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        match v {
            Value::String(s) if !s.is_empty() => out.push(s.clone()),
            _ => {
                return Err(CoreError::InvalidInput(format!(
                    "{field} entries must be non-empty strings"
                )));
            }
        }
    }
    Ok(out)
}

pub(crate) fn opt_enum<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    allowed: &[&str],
) -> CoreResult<Option<&'a str>> {
    let Some(s) = opt_str(obj, field)? else {
        return Ok(None);
    };
    if allowed.contains(&s) {
        Ok(Some(s))
    } else {
        Err(CoreError::InvalidInput(format!(
            "{field} must be one of: {}",
            allowed.join(", ")
        )))
    }
}

/// Prefix a field error with where it happened (`clusters[1].items[0].`), keeping other errors.
fn at_path(path: &str, e: CoreError) -> CoreError {
    match e {
        CoreError::InvalidInput(m) => CoreError::InvalidInput(format!("{path}{m}")),
        other => other,
    }
}

/// An optional string that counts as absent when empty.
pub(crate) fn opt_nonempty_str(obj: &Map<String, Value>, field: &str) -> CoreResult<Option<String>> {
    Ok(opt_str(obj, field)?.filter(|s| !s.is_empty()).map(str::to_owned))
}

fn parse_document_item(idx: usize, j: usize, v: &Value) -> CoreResult<DocumentCitationItem> {
    let path = format!("clusters[{idx}].items[{j}].");
    let Value::Object(o) = v else {
        return Err(CoreError::InvalidInput(format!(
            "clusters[{idx}].items[{j}] must be an object"
        )));
    };
    let at = |e| at_path(&path, e);
    Ok(DocumentCitationItem {
        key: req_nonempty_str(o, "key").map_err(at)?.trim().to_owned(),
        locator: opt_nonempty_str(o, "locator").map_err(at)?,
        label: opt_nonempty_str(o, "label").map_err(at)?,
        prefix: opt_nonempty_str(o, "prefix").map_err(at)?,
        suffix: opt_nonempty_str(o, "suffix").map_err(at)?,
        suppress_author: opt_bool(o, "suppress_author").map_err(at)?.unwrap_or(false),
        author_only: opt_bool(o, "author_only").map_err(at)?.unwrap_or(false),
    })
}

fn parse_document_cluster(idx: usize, v: &Value) -> CoreResult<DocumentCluster> {
    let path = format!("clusters[{idx}].");
    let Value::Object(c) = v else {
        return Err(CoreError::InvalidInput(format!(
            "clusters[{idx}] must be an object"
        )));
    };
    let at = |e| at_path(&path, e);
    let id = match opt_str(c, "id").map_err(at)?.map(str::trim) {
        Some(s) if !s.is_empty() => s.to_owned(),
        _ => format!("c{idx}"),
    };
    let note_index = opt_int_range(c, "note_index", 1, Some(i64::from(u32::MAX)))
        .map_err(at)?
        .map(|n| n as u32);
    let Some(Value::Array(raw_items)) = c.get("items") else {
        return Err(CoreError::InvalidInput(format!(
            "clusters[{idx}].items must be an array"
        )));
    };
    if raw_items.is_empty() || raw_items.len() > MAX_CLUSTER_ITEMS {
        return Err(CoreError::InvalidInput(format!(
            "clusters[{idx}].items must have between 1 and {MAX_CLUSTER_ITEMS} items"
        )));
    }
    let items = raw_items
        .iter()
        .enumerate()
        .map(|(j, item)| parse_document_item(idx, j, item))
        .collect::<CoreResult<Vec<_>>>()?;
    Ok(DocumentCluster {
        id,
        note_index,
        items,
    })
}

/// The `clusters` argument of `format_document`: 1 to [`MAX_DOCUMENT_CLUSTERS`] clusters with
/// unique ids (`c0`, `c1`, ... for those without one).
fn parse_document_clusters(obj: &Map<String, Value>) -> CoreResult<Vec<DocumentCluster>> {
    let Some(Value::Array(raw)) = obj.get("clusters") else {
        return Err(CoreError::InvalidInput("clusters must be an array".into()));
    };
    if raw.is_empty() || raw.len() > MAX_DOCUMENT_CLUSTERS {
        return Err(CoreError::InvalidInput(format!(
            "clusters must have between 1 and {MAX_DOCUMENT_CLUSTERS} items"
        )));
    }
    let mut seen = HashSet::with_capacity(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    for (idx, v) in raw.iter().enumerate() {
        let cluster = parse_document_cluster(idx, v)?;
        if !seen.insert(cluster.id.clone()) {
            return Err(CoreError::InvalidInput(format!(
                "clusters[{idx}].id \"{}\" is used twice; cluster ids must be unique",
                cluster.id
            )));
        }
        out.push(cluster);
    }
    Ok(out)
}

fn parse_cite_cluster_item(idx: usize, v: &Value) -> CoreResult<CiteClusterItemInput> {
    let path = format!("items[{idx}].");
    let Value::Object(o) = v else {
        return Err(CoreError::InvalidInput(format!(
            "items[{idx}] must be an object"
        )));
    };
    let at = |e| at_path(&path, e);
    let mut key_or_citekey: Option<String> = None;
    for alias in ["key", "id", "citekey"] {
        if let Some(found) = opt_str(o, alias)
            .map_err(&at)?
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            key_or_citekey = Some(found.to_owned());
            break;
        }
    }
    let Some(key_or_citekey) = key_or_citekey else {
        return Err(CoreError::InvalidInput(format!(
            "items[{idx}].key must be a non-empty string"
        )));
    };
    Ok(CiteClusterItemInput {
        key_or_citekey,
        locator: opt_nonempty_str(o, "locator").map_err(&at)?,
        label: opt_nonempty_str(o, "label").map_err(&at)?,
        prefix: opt_nonempty_str(o, "prefix").map_err(&at)?,
        suffix: opt_nonempty_str(o, "suffix").map_err(&at)?,
        suppress_author: opt_bool(o, "suppress_author")
            .map_err(&at)?
            .unwrap_or(false),
        author_only: opt_bool(o, "author_only").map_err(&at)?.unwrap_or(false),
    })
}

fn parse_cite_cluster_items(obj: &Map<String, Value>) -> CoreResult<Vec<CiteClusterItemInput>> {
    let Some(Value::Array(raw)) = obj.get("items") else {
        return Err(CoreError::InvalidInput("items must be an array".into()));
    };
    if raw.is_empty() || raw.len() > MAX_CLUSTER_ITEMS {
        return Err(CoreError::InvalidInput(format!(
            "items must have between 1 and {MAX_CLUSTER_ITEMS} items"
        )));
    }
    raw.iter()
        .enumerate()
        .map(|(idx, v)| parse_cite_cluster_item(idx, v))
        .collect()
}

// ---------------------------------------------------------------- tool dispatch

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CollectionTreeNode {
    key: String,
    name: String,
    item_count: i64,
    children: Vec<CollectionTreeNode>,
}

fn build_collection_tree(
    key: &str,
    by_key: &HashMap<String, &zn_db::db::collections::Collection>,
    children_of: &HashMap<String, Vec<String>>,
    seen: &mut HashSet<String>,
) -> Option<CollectionTreeNode> {
    if !seen.insert(key.to_owned()) {
        return None;
    }
    let c = by_key.get(key)?;
    let kids = children_of
        .get(key)
        .map(|ks| {
            ks.iter()
                .filter_map(|k| build_collection_tree(k, by_key, children_of, seen))
                .collect()
        })
        .unwrap_or_default();
    Some(CollectionTreeNode {
        key: c.key.clone(),
        name: c.name.clone(),
        item_count: c.item_count,
        children: kids,
    })
}

fn dispatch_builtin(
    db: &dyn SqlBackend,
    name: &str,
    obj: &Map<String, Value>,
    opts: &McpOptions<'_>,
) -> CoreResult<ToolResult> {
    match name {
        "list_libraries" => {
            let libs = list_libraries(db, false)?;
            let mut entries = Vec::with_capacity(libs.len());
            for l in libs {
                let pending = pending_count(db, l.id)?;
                entries.push(json!({
                    "id": l.id,
                    "name": l.name,
                    "type": l.library_type,
                    "editable": l.editable,
                    "pendingChanges": pending,
                }));
            }
            Ok(ToolResult::json_value(&json!({ "libraries": entries })))
        }
        "search_library" => {
            let query = req_nonempty_str(obj, "query")?;
            let lib = opt_library(db, obj)?;
            let limit = opt_int_range(obj, "limit", 1, Some(MAX_LIMIT))?.unwrap_or(DEFAULT_LIMIT);
            let offset = opt_int_range(obj, "offset", 0, None)?;
            let res = search_items(
                db,
                query,
                SearchOpts {
                    limit: Some(limit),
                    offset,
                    library: lib,
                },
            )?;
            let hits: Vec<Value> = res
                .hits
                .into_iter()
                .map(|h| {
                    let snippet = h.snippet.replace("<mark>", "**").replace("</mark>", "**");
                    json!({
                        "key": h.key,
                        "title": h.title,
                        "creators": h.creators_summary,
                        "year": h.year,
                        "matchedIn": h.matched_in,
                        "snippet": snippet,
                    })
                })
                .collect();
            Ok(ToolResult::json_value(&json!({
                "total": res.total,
                "offset": offset.unwrap_or(0),
                "returned": hits.len(),
                "hits": hits,
            })))
        }
        "list_items" => {
            let library = opt_library(db, obj)?;
            let collection = opt_str(obj, "collection")?.map(str::to_owned);
            let tag = opt_str(obj, "tag")?.map(str::to_owned);
            let unfiled = opt_bool(obj, "unfiled")?.unwrap_or(false);
            let trash = opt_bool(obj, "trash")?.unwrap_or(false);
            let q = opt_str(obj, "q")?.map(str::to_owned);
            let sort = opt_enum(obj, "sort", &["title", "creator", "year", "dateAdded"])?
                .map(str::to_owned);
            let dir = opt_enum(obj, "dir", &["asc", "desc"])?.map(str::to_owned);
            let limit = opt_int_range(obj, "limit", 1, Some(MAX_LIMIT))?.unwrap_or(DEFAULT_LIMIT);
            let offset = opt_int_range(obj, "offset", 0, None)?;
            let r = list_items(
                db,
                &ListOptions {
                    library,
                    collection,
                    tag,
                    unfiled,
                    trash,
                    q,
                    sort,
                    dir,
                    limit: Some(limit),
                    offset,
                    ..Default::default()
                },
            )?;
            let items: Vec<Value> = r
                .items
                .into_iter()
                .map(|i| {
                    json!({
                        "key": i.key,
                        "itemType": i.item_type,
                        "title": i.title,
                        "creators": i.creators_summary,
                        "year": i.year,
                        "publication": i.publication,
                        "dateAdded": i.date_added,
                        "attachments": i.attachment_count,
                        "notes": i.note_count,
                    })
                })
                .collect();
            Ok(ToolResult::json_value(&json!({
                "total": r.total,
                "offset": offset.unwrap_or(0),
                "returned": items.len(),
                "items": items,
            })))
        }
        "get_item" => {
            let key = req_nonempty_str(obj, "key")?;
            let Some(d) =
                get_item_detail_with(db, key, opts.base_dir.as_deref(), &|p| {
                    check_file_exists(Some(p), opts)
                })?
            else {
                return Ok(ToolResult::fail(format!("item not found: {key}")));
            };
            let names = collection_names(db)?;
            let note_rows = db.query_rows(
                "SELECT key, data FROM items WHERE parent_key = ? AND item_type = 'note' AND deleted = 0 ORDER BY date_added, key",
                &[SqlValue::Text(key.to_owned())],
            )?;
            let mut note_text = HashMap::new();
            for nr in note_rows {
                if let (Some(nk), Some(raw)) = (nr.get_str("key"), nr.get_str("data"))
                    && let Ok(parsed) = serde_json::from_str::<Value>(raw)
                {
                    let note_html = parsed.get("note").and_then(Value::as_str).unwrap_or("");
                    note_text.insert(nk.to_owned(), strip_html(note_html));
                }
            }
            let paths: HashMap<String, Option<String>> = attachments_of(db, key, opts)?
                .into_iter()
                .map(|a| (a.key, a.path))
                .collect();

            let children: Vec<Value> = d
                .children
                .into_iter()
                .map(|c| {
                    if c.item_type == "note" {
                        let txt = note_text.get(&c.key).map(String::as_str).unwrap_or("");
                        json!({
                            "key": c.key,
                            "itemType": "note",
                            "text": clip(txt, 4000),
                        })
                    } else {
                        json!({
                            "key": c.key,
                            "itemType": "attachment",
                            "title": c.title,
                            "contentType": c.content_type,
                            "linkMode": c.link_mode,
                            "path": paths.get(&c.key).cloned().flatten(),
                            "hasFile": c.has_file,
                            "annotationCount": c.annotation_count,
                        })
                    }
                })
                .collect();

            let mut out = clean_data(&d.data);
            out.insert(
                "tags".into(),
                Value::Array(d.tags.into_iter().map(|t| Value::String(t.tag)).collect()),
            );
            out.insert(
                "collections".into(),
                Value::Array(
                    d.collections
                        .into_iter()
                        .map(|k| {
                            let cname = names.get(&k).cloned().unwrap_or_else(|| k.clone());
                            json!({ "key": k, "name": cname })
                        })
                        .collect(),
                ),
            );
            out.insert("children".into(), Value::Array(children));
            Ok(ToolResult::json_value(&Value::Object(out)))
        }
        "get_fulltext" => {
            let key = req_nonempty_str(obj, "key")?;
            let max_chars = opt_int_range(obj, "maxChars", 1, Some(MAX_TEXT_CHARS as i64))?
                .map(|n| n as usize)
                .unwrap_or(DEFAULT_TEXT_CHARS);
            let offset = opt_int_range(obj, "offset", 0, None)?
                .map(|n| n as usize)
                .unwrap_or(0);
            let atts = resolve_attachments(db, key, opts)?;
            let Some(att) = best_of(&atts, |a| a.has_text) else {
                let why = if atts.is_empty() {
                    "it has no attachments"
                } else {
                    "none of its attachments has indexed text"
                };
                return Ok(ToolResult::text(format!(
                    "No full text is indexed for {key}: {why}. Try get_file_path to read the file directly."
                )));
            };
            let rows = db.query_rows(
                "SELECT content FROM fulltext WHERE attachment_key = ?",
                &[SqlValue::Text(att.key.clone())],
            )?;
            let content = rows
                .first()
                .and_then(|r| r.get_str("content"))
                .unwrap_or("");
            let total_chars = content.chars().count();
            let start = offset.min(total_chars);
            let end = (start + max_chars).min(total_chars);
            let slice: String = content.chars().skip(start).take(end - start).collect();
            let ct = att.content_type.as_deref().unwrap_or("unknown type");
            let more = if end < total_chars {
                format!("; call again with offset={end} for more")
            } else {
                "; end of text".to_owned()
            };
            let header = format!(
                "attachment {} ({ct}), characters {start}-{end} of {total_chars}{more}",
                att.key
            );
            Ok(ToolResult::text(format!("{header}\n\n{slice}")))
        }
        "get_annotations" => {
            let key = req_nonempty_str(obj, "key")?;
            let atts = resolve_attachments(db, key, opts)?;
            let mut out = Vec::new();
            for a in atts {
                for n in get_annotations(db, &a.key)? {
                    out.push(json!({
                        "attachment": a.key,
                        "id": n.get("id").cloned().unwrap_or(Value::Null),
                        "type": n.get("type").cloned().unwrap_or(Value::Null),
                        "text": n.get("text").and_then(Value::as_str).unwrap_or(""),
                        "comment": n.get("comment").and_then(Value::as_str).unwrap_or(""),
                        "pageLabel": n.get("pageLabel").and_then(Value::as_str).unwrap_or(""),
                        "color": n.get("color").and_then(Value::as_str).unwrap_or(""),
                    }));
                }
            }
            Ok(ToolResult::json_value(&json!({
                "total": out.len(),
                "annotations": out,
            })))
        }
        "list_collections" => {
            let lib = opt_library(db, obj)?.unwrap_or(USER_LIBRARY);
            let all = list_collections(db, lib)?;
            let by_key: HashMap<String, &zn_db::db::collections::Collection> =
                all.iter().map(|c| (c.key.clone(), c)).collect();
            let mut children_of: HashMap<String, Vec<String>> = HashMap::new();
            let mut root_keys = Vec::new();
            for c in &all {
                if let Some(pk) = c.parent_key.as_ref().filter(|pk| by_key.contains_key(*pk)) {
                    children_of.entry(pk.clone()).or_default().push(c.key.clone());
                } else {
                    root_keys.push(c.key.clone());
                }
            }
            let mut seen = HashSet::new();
            let roots: Vec<CollectionTreeNode> = root_keys
                .iter()
                .filter_map(|k| build_collection_tree(k, &by_key, &children_of, &mut seen))
                .collect();
            Ok(ToolResult::json_value(&json!({
                "total": all.len(),
                "collections": roots,
            })))
        }
        "create_collection" => {
            let coll_name = req_nonempty_str(obj, "name")?;
            let parent_key = opt_str(obj, "parentKey")?;
            let lib = opt_library(db, obj)?;
            let c = create_collection(
                db,
                coll_name,
                parent_key,
                lib,
                CreateCollectionOptions::default(),
            )?;
            Ok(ToolResult::json_value(&serde_json::to_value(c)?))
        }
        "add_to_collection" => {
            let collection_key = req_nonempty_str(obj, "collectionKey")?;
            let item_keys = req_str_array(obj, "itemKeys", 1, 500)?;
            let n = item_keys.len();
            add_items_to_collection(db, collection_key, &item_keys)?;
            Ok(ToolResult::text(format!(
                "Added {n} item(s) to collection {collection_key}."
            )))
        }
        "remove_from_collection" => {
            let collection_key = req_nonempty_str(obj, "collectionKey")?;
            let item_keys = req_str_array(obj, "itemKeys", 1, 500)?;
            let n = item_keys.len();
            remove_items_from_collection(db, collection_key, &item_keys)?;
            Ok(ToolResult::text(format!(
                "Removed {n} item(s) from collection {collection_key}."
            )))
        }
        "add_tags" => {
            let item_key = req_nonempty_str(obj, "itemKey")?;
            let tags = req_str_array(obj, "tags", 1, 100)?;
            add_tags(db, item_key, &tags)?;
            index_item(db, item_key)?;
            let detail = get_item_detail_with(db, item_key, opts.base_dir.as_deref(), &|p| {
                check_file_exists(Some(p), opts)
            })?
            .ok_or_else(|| CoreError::http(404, "item not found"))?;
            let tag_names: Vec<String> = detail.tags.into_iter().map(|t| t.tag).collect();
            Ok(ToolResult::json_value(&json!({
                "itemKey": item_key,
                "tags": tag_names,
            })))
        }
        "remove_tags" => {
            let item_key = req_nonempty_str(obj, "itemKey")?;
            let tags = req_str_array(obj, "tags", 1, 100)?;
            remove_tags(db, item_key, &tags)?;
            index_item(db, item_key)?;
            let detail = get_item_detail_with(db, item_key, opts.base_dir.as_deref(), &|p| {
                check_file_exists(Some(p), opts)
            })?
            .ok_or_else(|| CoreError::http(404, "item not found"))?;
            let tag_names: Vec<String> = detail.tags.into_iter().map(|t| t.tag).collect();
            Ok(ToolResult::json_value(&json!({
                "itemKey": item_key,
                "tags": tag_names,
            })))
        }
        "update_item" => {
            let key = req_nonempty_str(obj, "key")?;
            let Some(Value::Object(fields)) = obj.get("fields") else {
                return Err(CoreError::InvalidInput("fields must be an object".into()));
            };
            if fields.is_empty() {
                return Ok(ToolResult::fail("fields is empty"));
            }
            let bad: Vec<String> = fields
                .keys()
                .filter_map(|k| protected_reason(k).map(|why| format!("{k}: {why}")))
                .collect();
            if !bad.is_empty() {
                return Ok(ToolResult::fail(bad.join("; ")));
            }
            let d = patch_item(db, key, fields)?;
            index_item(db, key)?;
            Ok(ToolResult::json_value(&Value::Object(clean_data(&d.data))))
        }
        "trash_item" => {
            let key = req_nonempty_str(obj, "key")?;
            let mut patch = Map::new();
            patch.insert("deleted".into(), Value::from(1));
            patch_item(db, key, &patch)?;
            index_item(db, key)?;
            Ok(ToolResult::text(format!("Moved {key} to the trash.")))
        }
        "restore_item" => {
            let key = req_nonempty_str(obj, "key")?;
            let mut patch = Map::new();
            patch.insert("deleted".into(), Value::from(0));
            patch_item(db, key, &patch)?;
            index_item(db, key)?;
            Ok(ToolResult::text(format!("Restored {key} from the trash.")))
        }
        "get_file_path" => {
            let key = req_nonempty_str(obj, "key")?;
            let atts = resolve_attachments(db, key, opts)?;
            if atts.is_empty() {
                return Ok(ToolResult::text(format!("Item {key} has no attachments.")));
            }
            let att = best_of(&atts, |a| a.has_file)
                .or_else(|| best_of(&atts, |_| true))
                .unwrap();
            let Some(ref path) = att.path else {
                return Ok(ToolResult::text(format!(
                    "Attachment {} has no local file path (linked URL only).",
                    att.key
                )));
            };
            if !att.has_file {
                return Ok(ToolResult::text(format!(
                    "Attachment {} points to {path}, but that file does not exist on disk.",
                    att.key
                )));
            }
            Ok(ToolResult::json_value(&json!({
                "attachment": att.key,
                "contentType": att.content_type,
                "path": path,
            })))
        }
        "format_bibliography" => {
            let keys = req_str_array(obj, "keys", 1, 500)?;
            let style = opt_str(obj, "style")?.map(str::to_owned);
            let format = opt_enum(obj, "format", &["text", "html", "rtf"])?
                .unwrap_or("text")
                .to_owned();
            let mode = opt_enum(obj, "mode", &["bibliography", "citation"])?.map(str::to_owned);
            let Some(cite) = opts.cite else {
                return Ok(ToolResult::fail(CITE_NOT_CONFIGURED));
            };
            let text = cite.format(
                db,
                &BibliographyRequest {
                    keys,
                    style,
                    format,
                    mode,
                },
            )?;
            Ok(ToolResult::text(text))
        }
        "format_document" => {
            let style = opt_str(obj, "style")?.map(str::to_owned);
            let format = opt_enum(obj, "format", &["text", "html"])?
                .unwrap_or("text")
                .to_owned();
            let bibliography = opt_bool(obj, "bibliography")?.unwrap_or(true);
            let uncited = if matches!(obj.get("uncited"), None | Some(Value::Null)) {
                Vec::new()
            } else {
                req_str_array(obj, "uncited", 0, MAX_UNCITED_KEYS)?
            };
            let clusters = parse_document_clusters(obj)?;
            let Some(cite) = opts.cite else {
                return Ok(ToolResult::fail(CITE_NOT_CONFIGURED));
            };
            let formatted = cite.format_document(
                db,
                &DocumentRequest {
                    style,
                    format,
                    clusters,
                    uncited,
                    bibliography,
                },
            )?;
            Ok(ToolResult::json_value(&serde_json::to_value(&formatted)?))
        }
        "cite_cluster" => {
            let items = parse_cite_cluster_items(obj)?;
            let format = opt_enum(
                obj,
                "format",
                &["formatted", "pandoc", "latex", "scannable", "bibliography"],
            )?
            .unwrap_or("formatted")
            .to_owned();
            let style = opt_nonempty_str(obj, "style")?;
            let locale = opt_nonempty_str(obj, "locale")?;
            let latex_command = opt_nonempty_str(obj, "latex_command")?;
            let Some(cite) = opts.cite else {
                return Ok(ToolResult::fail(CITE_RUNTIME_REQUIRED));
            };
            let formatted = cite.cite_cluster(
                db,
                &CiteClusterRequest {
                    items,
                    format,
                    style,
                    locale,
                    latex_command,
                },
            )?;
            Ok(ToolResult::json_value(&serde_json::to_value(&formatted)?))
        }
        "scan_document_citations" => {
            let input_path = opt_nonempty_str(obj, "input_path")?;
            let output_path = opt_nonempty_str(obj, "output_path")?;
            let content = opt_str(obj, "content")?.map(str::to_owned);
            let kind =
                opt_enum(obj, "kind", &["docx", "odt", "rtf", "markdown"])?.map(str::to_owned);
            let style = opt_nonempty_str(obj, "style")?;
            let locale = opt_nonempty_str(obj, "locale")?;
            let include_bibliography = opt_bool(obj, "include_bibliography")?.unwrap_or(true);
            let in_place = opt_bool(obj, "in_place")?.unwrap_or(false);
            let dry_run = opt_bool(obj, "dry_run")?.unwrap_or(false);
            let has_content = content.as_deref().is_some_and(|s| !s.trim().is_empty());
            if input_path.is_none() && !has_content {
                return Err(CoreError::InvalidInput(
                    "either input_path or content must be provided".into(),
                ));
            }
            if in_place && input_path.is_none() {
                return Err(CoreError::InvalidInput(
                    "in_place requires input_path".into(),
                ));
            }
            check_scan_paths(
                input_path.as_deref(),
                output_path.as_deref(),
                kind.as_deref(),
                in_place,
            )?;
            let Some(cite) = opts.cite else {
                return Ok(ToolResult::fail(CITE_RUNTIME_REQUIRED));
            };
            let scanned = cite.scan_document(
                db,
                &ScanDocumentRequest {
                    input_path,
                    output_path,
                    content,
                    kind,
                    style,
                    locale,
                    include_bibliography,
                    in_place,
                    dry_run,
                },
            )?;
            Ok(ToolResult::json_value(&serde_json::to_value(&scanned)?))
        }
        "refresh_rich_citations" => {
            let plain = opt_str(obj, "plain")?.map(str::to_owned);
            let html = opt_str(obj, "html")?.map(str::to_owned);
            let style = opt_nonempty_str(obj, "style")?;
            let locale = opt_nonempty_str(obj, "locale")?;
            let include_bibliography = opt_bool(obj, "include_bibliography")?.unwrap_or(true);
            let has_plain = plain.as_deref().is_some_and(|s| !s.trim().is_empty());
            let has_html = html.as_deref().is_some_and(|s| !s.trim().is_empty());
            if !has_plain && !has_html {
                return Err(CoreError::InvalidInput(
                    "either plain or html must be provided".into(),
                ));
            }
            let Some(cite) = opts.cite else {
                return Ok(ToolResult::fail(CITE_RUNTIME_REQUIRED));
            };
            let refreshed = cite.refresh_rich_citations(
                db,
                &RefreshRichRequest {
                    plain,
                    html,
                    style,
                    locale,
                    include_bibliography,
                },
            )?;
            Ok(ToolResult::json_value(&serde_json::to_value(&refreshed)?))
        }
        "pdf_inspect" | "pdf_render_page" | "pdf_annotate" | "pdf_edit" => {
            crate::mcp::pdf_tools::dispatch_pdf_tool(db, name, obj, opts)
        }
        _ => Ok(ToolResult::fail(format!("Tool {name} not found"))),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::annotations::upsert_annotations;
    use zn_db::db::attachments::insert_attachment_row;
    use zn_db::db::items::create_item;
    use zn_db::db::libraries::{GroupInfo, upsert_group_library};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_search::search::fts::rebuild_search_index;
    use zn_base::traits::FsBackend;
    use std::collections::BTreeMap;

    mod parity;

    struct MemFs {
        files: BTreeMap<String, Vec<u8>>,
    }

    impl MemFs {
        fn new() -> Self {
            Self {
                files: BTreeMap::new(),
            }
        }
    }

    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| CoreError::Io("not found".into()))
        }
        fn write_bytes(&self, _path: &str, _data: &[u8]) -> CoreResult<()> {
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.files.contains_key(path)
        }
        fn remove_file(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(vec![])
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            self.files
                .get(path)
                .map(|b| b.len() as u64)
                .ok_or_else(|| CoreError::Io("not found".into()))
        }
    }

    struct Fixture {
        db: RusqliteBackend,
        fs: MemFs,
        pdf_path: String,
    }

    fn build_fixture() -> Fixture {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut fs = MemFs::new();
        let pdf_path = "/fake/paper1.pdf".to_owned();
        fs.files.insert(pdf_path.clone(), b"%PDF-1.4\n".to_vec());

        // AAAAAAA1: journalArticle with note, pdf attachment, fulltext, annotation, tags, collection
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, publication, data, date_added, date_modified, library_id)
             VALUES('AAAAAAA1', 'journalArticle', 'Deep learning for radiology', 'Smith J', 2023, 'Radiology', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 1)",
            &[SqlValue::Text(json!({
                "key": "AAAAAAA1",
                "itemType": "journalArticle",
                "title": "Deep learning for radiology",
                "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Smith" }],
                "date": "2023",
                "publicationTitle": "Radiology",
                "tags": [{"tag": "imaging"}, {"tag": "ml"}],
                "collections": ["COLLAAA1"]
            }).to_string())],
        ).unwrap();
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES('AAAAAAA1', 'imaging', 0), ('AAAAAAA1', 'ml', 0)",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO collections(key, name, parent_key, library_id) VALUES('COLLAAA1', 'Radiology', NULL, 1), ('COLLAAA2', 'Sub', 'COLLAAA1', 1)",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO collection_items(collection_key, item_key) VALUES('COLLAAA1', 'AAAAAAA1')",
            &[],
        ).unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
             VALUES('NOTE0001', 'note', 'AAAAAAA1', '', ?, '2024-01-01T00:00:01Z', '2024-01-01T00:00:01Z', 1)",
            &[SqlValue::Text(json!({
                "key": "NOTE0001",
                "itemType": "note",
                "parentItem": "AAAAAAA1",
                "note": "<p>Great transformer paper &amp; notes</p>"
            }).to_string())],
        ).unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
             VALUES('ATT00002', 'attachment', 'AAAAAAA1', 'paper1.pdf', ?, '2024-01-01T00:00:02Z', '2024-01-01T00:00:02Z', 1)",
            &[SqlValue::Text(json!({
                "key": "ATT00002",
                "itemType": "attachment",
                "parentItem": "AAAAAAA1",
                "title": "paper1.pdf"
            }).to_string())],
        ).unwrap();
        insert_attachment_row(
            &db,
            "ATT00002",
            "imported_file",
            Some("application/pdf"),
            Some(&pdf_path),
            None,
        )
        .unwrap();
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00002', 'convolutional networks detect pulmonary nodules accurately', 'pdf', '2024-01-01T00:00:00Z')",
            &[],
        ).unwrap();
        upsert_annotations(
            &db,
            "ATT00002",
            &[json!({
                "id": "ANNO0001",
                "type": "highlight",
                "text": "pulmonary nodules",
                "comment": "important",
                "pageLabel": "3",
                "color": "#ffd400",
                "sortIndex": "00002|000000|00000"
            })],
        )
        .unwrap();

        // BBBBBBB2: no attachments, tagged imaging
        db.execute(
            "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified, library_id)
             VALUES('BBBBBBB2', 'journalArticle', 'Imaging review', 'Doe J', 2022, ?, '2024-01-02T00:00:00Z', '2024-01-02T00:00:00Z', 1)",
            &[SqlValue::Text(json!({
                "key": "BBBBBBB2",
                "itemType": "journalArticle",
                "title": "Imaging review",
                "creators": [{ "creatorType": "author", "firstName": "John", "lastName": "Doe" }],
                "date": "2022",
                "tags": [{"tag": "imaging"}]
            }).to_string())],
        ).unwrap();
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES('BBBBBBB2', 'imaging', 0)",
            &[],
        ).unwrap();

        // CCCCCCC3: trashed
        db.execute(
            "INSERT INTO items(key, item_type, title, data, deleted, date_added, date_modified, library_id)
             VALUES('CCCCCCC3', 'journalArticle', 'Old trashed paper', ?, 1, '2024-01-03T00:00:00Z', '2024-01-03T00:00:00Z', 1)",
            &[SqlValue::Text(json!({
                "key": "CCCCCCC3",
                "itemType": "journalArticle",
                "title": "Old trashed paper",
                "deleted": 1
            }).to_string())],
        ).unwrap();

        // DDDDDDD4: missing file attachment, genetics / zebra
        db.execute(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
             VALUES('DDDDDDD4', 'journalArticle', 'Zebra genetics', ?, '2024-01-04T00:00:00Z', '2024-01-04T00:00:00Z', 1)",
            &[SqlValue::Text(json!({
                "key": "DDDDDDD4",
                "itemType": "journalArticle",
                "title": "Zebra genetics"
            }).to_string())],
        ).unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
             VALUES('ATT00004', 'attachment', 'DDDDDDD4', 'missing.pdf', ?, '2024-01-04T00:00:01Z', '2024-01-04T00:00:01Z', 1)",
            &[SqlValue::Text(json!({
                "key": "ATT00004",
                "itemType": "attachment",
                "parentItem": "DDDDDDD4",
                "title": "missing.pdf"
            }).to_string())],
        ).unwrap();
        insert_attachment_row(
            &db,
            "ATT00004",
            "imported_file",
            Some("application/pdf"),
            Some("/fake/does-not-exist.pdf"),
            None,
        )
        .unwrap();

        rebuild_search_index(&db).unwrap();
        Fixture { db, fs, pdf_path }
    }

    fn call(fx: &Fixture, name: &str, args: Value) -> (String, Option<Value>, bool) {
        let opts = McpOptions {
            fs: Some(&fx.fs),
            ..Default::default()
        };
        let r = call_builtin_tool(&fx.db, name, &args, &opts);
        let t = r.content[0].text.clone();
        let parsed = serde_json::from_str::<Value>(&t).ok();
        (t, parsed, r.is_error.unwrap_or(false))
    }

    #[test]
    fn lists_all_25_tools_with_annotations() {
        let defs = builtin_tool_defs();
        assert_eq!(defs.len(), 25);
        let mut names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        names.sort();
        let mut expected = BUILTIN_TOOL_NAMES.to_vec();
        expected.sort();
        assert_eq!(names, expected);

        let by: HashMap<&str, &ToolDef> = defs.iter().map(|d| (d.name.as_str(), d)).collect();
        assert!(by["search_library"].annotations.read_only_hint);
        assert!(by["trash_item"].annotations.destructive_hint);
        assert!(!by["add_tags"].annotations.read_only_hint);
    }

    #[test]
    fn read_tools_parity() {
        let fx = build_fixture();

        // search_library
        let (_, r, err) = call(&fx, "search_library", json!({ "query": "pulmonary nodules" }));
        assert!(!err);
        let r = r.unwrap();
        assert_eq!(r["total"], 1);
        let h = &r["hits"][0];
        assert_eq!(h["key"], "AAAAAAA1");
        assert!(h["matchedIn"].as_array().unwrap().contains(&json!("fulltext")));
        let snip = h["snippet"].as_str().unwrap();
        assert!(snip.contains("**"));
        assert!(!snip.contains("<mark>"));

        let (_, none, _) = call(&fx, "search_library", json!({ "query": "qqqqzzzz" }));
        assert_eq!(none.unwrap()["total"], 0);

        // list_items
        let (_, all, _) = call(&fx, "list_items", json!({}));
        assert_eq!(all.unwrap()["total"], 3);
        let (_, tagged, _) = call(
            &fx,
            "list_items",
            json!({ "tag": "imaging", "sort": "title", "dir": "asc" }),
        );
        let tagged_val = tagged.unwrap();
        let keys: Vec<&str> = tagged_val["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, vec!["AAAAAAA1", "BBBBBBB2"]);

        let (_, trash, _) = call(&fx, "list_items", json!({ "trash": true }));
        assert_eq!(trash.unwrap()["items"][0]["key"], "CCCCCCC3");

        // get_item
        let (_, item, _) = call(&fx, "get_item", json!({ "key": "AAAAAAA1" }));
        let item = item.unwrap();
        assert_eq!(item["title"], "Deep learning for radiology");
        assert_eq!(item["tags"], json!(["imaging", "ml"]));
        assert_eq!(
            item["collections"],
            json!([{ "key": "COLLAAA1", "name": "Radiology" }])
        );
        let children = item["children"].as_array().unwrap();
        let note = children.iter().find(|c| c["itemType"] == "note").unwrap();
        assert_eq!(note["text"], "Great transformer paper & notes");
        let pdf = children.iter().find(|c| c["key"] == "ATT00002").unwrap();
        assert_eq!(pdf["path"], fx.pdf_path);
        assert_eq!(pdf["hasFile"], true);
        assert_eq!(pdf["annotationCount"], 1);

        let (_, _, miss_err) = call(&fx, "get_item", json!({ "key": "NOPE0000" }));
        assert!(miss_err);

        // get_fulltext
        let (ft, _, ft_err) = call(&fx, "get_fulltext", json!({ "key": "AAAAAAA1", "maxChars": 10 }));
        assert!(!ft_err);
        assert!(ft.contains("attachment ATT00002"));
        assert!(ft.contains("characters 0-10 of"));
        assert!(ft.contains("offset=10"));
        assert!(ft.contains("convolutio"));

        let (ft2, _, _) = call(
            &fx,
            "get_fulltext",
            json!({ "key": "ATT00002", "offset": 10, "maxChars": 5 }),
        );
        assert!(ft2.contains("characters 10-15"));

        let (no_ft, _, no_ft_err) = call(&fx, "get_fulltext", json!({ "key": "BBBBBBB2" }));
        assert!(!no_ft_err);
        assert!(no_ft.contains("No full text is indexed"));

        // get_annotations
        let (_, ann, _) = call(&fx, "get_annotations", json!({ "key": "ATT00002" }));
        let ann = ann.unwrap();
        assert_eq!(ann["total"], 1);
        assert_eq!(ann["annotations"][0]["id"], "ANNO0001");
        let (_, ann_p, _) = call(&fx, "get_annotations", json!({ "key": "AAAAAAA1" }));
        assert_eq!(ann_p.unwrap()["total"], 1);

        // list_collections
        let (_, cols, _) = call(&fx, "list_collections", json!({}));
        let cols = cols.unwrap();
        assert_eq!(cols["total"], 2);
        assert_eq!(cols["collections"][0]["key"], "COLLAAA1");
        assert_eq!(cols["collections"][0]["itemCount"], 1);
        assert_eq!(cols["collections"][0]["children"][0]["key"], "COLLAAA2");

        // get_file_path
        let (_, fp, _) = call(&fx, "get_file_path", json!({ "key": "AAAAAAA1" }));
        assert_eq!(fp.unwrap()["path"], fx.pdf_path);
        let (miss_fp, _, _) = call(&fx, "get_file_path", json!({ "key": "DDDDDDD4" }));
        assert!(miss_fp.contains("does not exist"));
        let (no_att, _, _) = call(&fx, "get_file_path", json!({ "key": "BBBBBBB2" }));
        assert!(no_att.contains("no attachments"));
    }

    #[test]
    fn write_tools_and_groups_parity() {
        let fx = build_fixture();

        // create_collection, add/remove items
        let (_, c, _) = call(
            &fx,
            "create_collection",
            json!({ "name": "Agents", "parentKey": "COLLAAA1" }),
        );
        let c = c.unwrap();
        assert_eq!(c["name"], "Agents");
        let ckey = c["key"].as_str().unwrap().to_owned();
        call(
            &fx,
            "add_to_collection",
            json!({ "collectionKey": ckey, "itemKeys": ["BBBBBBB2", "DDDDDDD4"] }),
        );
        let (_, li, _) = call(&fx, "list_items", json!({ "collection": ckey }));
        assert_eq!(li.unwrap()["total"], 2);
        call(
            &fx,
            "remove_from_collection",
            json!({ "collectionKey": ckey, "itemKeys": ["DDDDDDD4"] }),
        );
        let (_, li2, _) = call(&fx, "list_items", json!({ "collection": ckey }));
        assert_eq!(li2.unwrap()["total"], 1);
        assert!(call(&fx, "add_to_collection", json!({ "collectionKey": ckey, "itemKeys": ["NOPE0000"] })).2);
        assert!(call(&fx, "create_collection", json!({ "name": "x", "parentKey": "NOPE0000" })).2);

        // add_tags / remove_tags re-index
        assert_eq!(
            call(&fx, "search_library", json!({ "query": "newtagword" })).1.unwrap()["total"],
            0
        );
        let (_, tagged, _) = call(
            &fx,
            "add_tags",
            json!({ "itemKey": "BBBBBBB2", "tags": ["newtagword", "imaging"] }),
        );
        assert_eq!(tagged.unwrap()["tags"], json!(["imaging", "newtagword"]));
        assert_eq!(
            call(&fx, "search_library", json!({ "query": "newtagword" })).1.unwrap()["total"],
            1
        );
        call(
            &fx,
            "remove_tags",
            json!({ "itemKey": "BBBBBBB2", "tags": ["newtagword"] }),
        );
        assert_eq!(
            call(&fx, "search_library", json!({ "query": "newtagword" })).1.unwrap()["total"],
            0
        );

        // update_item
        let (_, up, _) = call(
            &fx,
            "update_item",
            json!({ "key": "BBBBBBB2", "fields": { "title": "Surgical atlas", "DOI": "10.1/abc" } }),
        );
        let up = up.unwrap();
        assert_eq!(up["title"], "Surgical atlas");
        assert_eq!(up["DOI"], "10.1/abc");
        assert_eq!(
            call(&fx, "search_library", json!({ "query": "atlas" })).1.unwrap()["total"],
            1
        );
        for f in ["key", "itemType", "tags", "deleted"] {
            assert!(
                call(
                    &fx,
                    "update_item",
                    json!({ "key": "BBBBBBB2", "fields": { (f): "x" } })
                )
                .2
            );
        }
        assert!(call(&fx, "update_item", json!({ "key": "BBBBBBB2", "fields": {} })).2);
        assert!(call(&fx, "update_item", json!({ "key": "NOPE0000", "fields": { "title": "x" } })).2);

        // trash_item / restore_item
        call(&fx, "trash_item", json!({ "key": "DDDDDDD4" }));
        assert_eq!(
            call(&fx, "search_library", json!({ "query": "zebra" })).1.unwrap()["total"],
            0
        );
        assert_eq!(
            call(&fx, "list_items", json!({ "trash": true })).1.unwrap()["total"],
            2
        );
        call(&fx, "restore_item", json!({ "key": "DDDDDDD4" }));
        assert_eq!(
            call(&fx, "search_library", json!({ "query": "genetics" })).1.unwrap()["total"],
            1
        );

        // group libraries
        let g = upsert_group_library(
            &fx.db,
            &GroupInfo {
                group_id: 100,
                name: "Lab".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        let ro = upsert_group_library(
            &fx.db,
            &GroupInfo {
                group_id: 200,
                name: "Journal club".into(),
                editable: true,
                files_editable: true,
                version: 1,
            },
        )
        .unwrap();
        let mut gm = Map::new();
        gm.insert("itemType".into(), json!("journalArticle"));
        gm.insert("title".into(), json!("Pancreatic group paper"));
        let made = create_item(&fx.db, &gm, Some(g.id), Default::default()).unwrap();
        let mut rm = Map::new();
        rm.insert("itemType".into(), json!("journalArticle"));
        rm.insert("title".into(), json!("Pancreatic read-only paper"));
        create_item(&fx.db, &rm, Some(ro.id), Default::default()).unwrap();
        upsert_group_library(
            &fx.db,
            &GroupInfo {
                group_id: 200,
                name: "Journal club".into(),
                editable: false,
                files_editable: false,
                version: 2,
            },
        )
        .unwrap();
        rebuild_search_index(&fx.db).unwrap();

        let (_, libs, _) = call(&fx, "list_libraries", json!({}));
        let libs_summary: Vec<(String, String, bool)> = libs.unwrap()["libraries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| {
                (
                    l["name"].as_str().unwrap().to_owned(),
                    l["type"].as_str().unwrap().to_owned(),
                    l["editable"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            libs_summary,
            vec![
                ("My Library".into(), "user".into(), true),
                ("Journal club".into(), "group".into(), false),
                ("Lab".into(), "group".into(), true),
            ]
        );
        let (_, g_search, _) = call(
            &fx,
            "search_library",
            json!({ "query": "pancreatic", "library": g.id }),
        );
        assert_eq!(
            g_search.unwrap()["hits"][0]["key"],
            made.data["key"].as_str().unwrap()
        );
        let (denied_txt, _, denied_err) = call(
            &fx,
            "create_collection",
            json!({ "name": "Nope", "library": ro.id }),
        );
        assert!(denied_err);
        assert!(denied_txt.contains("read-only"));
    }

    /// Records the request it gets and answers with the keys of each cluster joined by `+`.
    #[derive(Default)]
    struct FakeDocFormatter {
        seen: std::cell::RefCell<Option<DocumentRequest>>,
    }

    impl BibliographyFormatter for FakeDocFormatter {
        fn format(&self, _db: &dyn SqlBackend, _req: &BibliographyRequest) -> CoreResult<String> {
            Ok(String::new())
        }

        fn format_document(
            &self,
            _db: &dyn SqlBackend,
            req: &DocumentRequest,
        ) -> CoreResult<DocumentFormatted> {
            *self.seen.borrow_mut() = Some(req.clone());
            Ok(DocumentFormatted {
                engine: "fake".into(),
                style: req.style.clone().unwrap_or_else(|| "default-style".into()),
                format: req.format.clone(),
                citations: req
                    .clusters
                    .iter()
                    .map(|c| DocumentCitation {
                        id: c.id.clone(),
                        text: c.items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>().join("+"),
                    })
                    .collect(),
                bibliography: req.bibliography.then(|| "BIB".to_owned()),
                bibliography_entries: None,
            })
        }
    }

    /// A host formatter that only knows `format` (keeps the default `format_document`).
    struct BibliographyOnly;

    impl BibliographyFormatter for BibliographyOnly {
        fn format(&self, _db: &dyn SqlBackend, _req: &BibliographyRequest) -> CoreResult<String> {
            Ok("bibliography".into())
        }
    }

    fn call_document(cite: Option<&dyn BibliographyFormatter>, args: Value) -> (String, bool) {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let opts = McpOptions {
            cite,
            ..Default::default()
        };
        let r = call_builtin_tool(&db, "format_document", &args, &opts);
        (r.content[0].text.clone(), r.is_error.unwrap_or(false))
    }

    #[test]
    fn format_document_parses_clusters_and_fills_defaults() {
        let fake = FakeDocFormatter::default();
        let (text, err) = call_document(
            Some(&fake),
            json!({
                "clusters": [
                    { "items": [{
                        "key": "AAAAAAA1", "locator": "12", "label": "page",
                        "prefix": "see ", "suffix": ", emphasis added", "suppress_author": true
                    }] },
                    { "id": "second", "note_index": 3, "items": [
                        { "key": "BBBBBBB2" },
                        { "key": "AAAAAAA1", "author_only": true, "locator": "" }
                    ] }
                ],
                "uncited": ["CCCCCCC3"]
            }),
        );
        assert!(!err, "{text}");

        // Defaults: Quick Copy style (None), text, with the reference list.
        let seen = fake.seen.borrow().clone().expect("formatter was called");
        assert_eq!(seen.style, None);
        assert_eq!(seen.format, "text");
        assert!(seen.bibliography);
        assert_eq!(seen.uncited, vec!["CCCCCCC3".to_owned()]);
        let ids: Vec<&str> = seen.clusters.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["c0", "second"]);
        assert_eq!(seen.clusters[0].note_index, None);
        assert_eq!(seen.clusters[1].note_index, Some(3));
        assert_eq!(
            seen.clusters[0].items,
            vec![DocumentCitationItem {
                key: "AAAAAAA1".into(),
                locator: Some("12".into()),
                label: Some("page".into()),
                prefix: Some("see ".into()),
                suffix: Some(", emphasis added".into()),
                suppress_author: true,
                author_only: false,
            }]
        );
        // An empty string counts as absent; flags default to false.
        assert_eq!(
            seen.clusters[1].items[1],
            DocumentCitationItem {
                key: "AAAAAAA1".into(),
                author_only: true,
                ..Default::default()
            }
        );

        // The answer is the formatter's result as JSON; absent optional parts are left out.
        let out: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(out["engine"], "fake");
        assert_eq!(out["style"], "default-style");
        assert_eq!(out["format"], "text");
        assert_eq!(
            out["citations"],
            json!([
                { "id": "c0", "text": "AAAAAAA1" },
                { "id": "second", "text": "BBBBBBB2+AAAAAAA1" }
            ])
        );
        assert_eq!(out["bibliography"], "BIB");
        assert!(out.get("bibliography_entries").is_none());
    }

    #[test]
    fn format_document_passes_style_html_and_no_bibliography() {
        let fake = FakeDocFormatter::default();
        let (text, err) = call_document(
            Some(&fake),
            json!({
                "style": "apa",
                "format": "html",
                "bibliography": false,
                "clusters": [{ "items": [{ "key": "AAAAAAA1" }] }]
            }),
        );
        assert!(!err, "{text}");
        let seen = fake.seen.borrow().clone().unwrap();
        assert_eq!(seen.style.as_deref(), Some("apa"));
        assert_eq!(seen.format, "html");
        assert!(!seen.bibliography);
        let out: Value = serde_json::from_str(&text).unwrap();
        assert!(out.get("bibliography").is_none(), "{text}");
    }

    #[test]
    fn format_document_rejects_bad_arguments_before_calling_the_formatter() {
        let item = json!({ "key": "AAAAAAA1" });
        let cases: Vec<(Value, &str)> = vec![
            (json!({}), "clusters must be an array"),
            (json!({ "clusters": "AAAAAAA1" }), "clusters must be an array"),
            (json!({ "clusters": [] }), "clusters must have between 1 and"),
            (json!({ "clusters": [5] }), "clusters[0] must be an object"),
            (json!({ "clusters": [{}] }), "clusters[0].items must be an array"),
            (
                json!({ "clusters": [{ "items": [] }] }),
                "clusters[0].items must have between 1 and",
            ),
            (
                json!({ "clusters": [{ "items": [{ "locator": "1" }] }] }),
                "clusters[0].items[0].key must be a non-empty string",
            ),
            (
                json!({ "clusters": [{ "items": [item.clone()] }, { "items": [{ "key": "" }] }] }),
                "clusters[1].items[0].key must be a non-empty string",
            ),
            (
                json!({ "clusters": [{ "items": [{ "key": "A", "suppress_author": "yes" }] }] }),
                "clusters[0].items[0].suppress_author must be a boolean",
            ),
            (
                json!({ "clusters": [{ "note_index": 0, "items": [item.clone()] }] }),
                "clusters[0].note_index must be >= 1",
            ),
            (
                json!({ "clusters": [
                    { "id": "a", "items": [item.clone()] },
                    { "id": "a", "items": [item.clone()] }
                ] }),
                "cluster ids must be unique",
            ),
            (
                json!({ "format": "rtf", "clusters": [{ "items": [item.clone()] }] }),
                "format must be one of: text, html",
            ),
            (
                json!({ "bibliography": "yes", "clusters": [{ "items": [item.clone()] }] }),
                "bibliography must be a boolean",
            ),
            (
                json!({ "uncited": "AAAAAAA1", "clusters": [{ "items": [item.clone()] }] }),
                "uncited must be an array",
            ),
        ];
        for (args, expected) in cases {
            let fake = FakeDocFormatter::default();
            let (text, err) = call_document(Some(&fake), args.clone());
            assert!(err, "expected an error for {args}: {text}");
            assert!(text.contains(expected), "for {args}: {text}");
            assert!(fake.seen.borrow().is_none(), "formatter was called for {args}");
        }
    }

    #[test]
    fn format_document_without_a_document_formatter_is_not_configured() {
        let args = json!({ "clusters": [{ "items": [{ "key": "AAAAAAA1" }] }] });

        let (none_text, none_err) = call_document(None, args.clone());
        assert!(none_err);
        assert_eq!(none_text, "bibliography formatting is not configured in this host");

        // A host formatter that only does format_bibliography gives the same answer.
        let (default_text, default_err) = call_document(Some(&BibliographyOnly), args);
        assert!(default_err);
        assert_eq!(default_text, none_text);
    }

    #[test]
    fn format_document_tool_can_download_styles_and_is_not_read_only() {
        let defs = builtin_tool_defs();
        let def = defs.iter().find(|d| d.name == "format_document").unwrap();
        assert!(!def.annotations.read_only_hint);
        assert!(!def.annotations.destructive_hint);
        assert!(def.annotations.idempotent_hint);
        assert!(def.annotations.open_world_hint);
        assert_eq!(def.input_schema["required"], json!(["clusters"]));
        assert!(BUILTIN_TOOL_NAMES.contains(&"format_document"));
    }

    #[derive(Default)]
    struct FakeUniversalFormatter {
        seen_cluster: std::cell::RefCell<Option<CiteClusterRequest>>,
        seen_scan: std::cell::RefCell<Option<ScanDocumentRequest>>,
        seen_refresh: std::cell::RefCell<Option<RefreshRichRequest>>,
    }

    impl BibliographyFormatter for FakeUniversalFormatter {
        fn format(&self, _db: &dyn SqlBackend, _req: &BibliographyRequest) -> CoreResult<String> {
            Ok(String::new())
        }

        fn cite_cluster(
            &self,
            _db: &dyn SqlBackend,
            req: &CiteClusterRequest,
        ) -> CoreResult<CiteClusterFormatted> {
            *self.seen_cluster.borrow_mut() = Some(req.clone());
            let joined = req
                .items
                .iter()
                .map(|i| i.key_or_citekey.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let is_formatted = req.format == "formatted";
            Ok(CiteClusterFormatted {
                format: req.format.clone(),
                style: req.style.clone().unwrap_or_else(|| "apa".into()),
                plain: format!("({joined})"),
                html: is_formatted
                    .then(|| format!("<a href=\"#zn-cite:v1:{joined}\">({joined})</a>")),
                zn_cite_href: is_formatted.then(|| format!("#zn-cite:v1:{joined}")),
            })
        }

        fn scan_document(
            &self,
            _db: &dyn SqlBackend,
            req: &ScanDocumentRequest,
        ) -> CoreResult<ScanDocumentToolResult> {
            *self.seen_scan.borrow_mut() = Some(req.clone());
            Ok(ScanDocumentToolResult {
                kind: req.kind.clone().unwrap_or_else(|| "markdown".into()),
                dry_run: req.dry_run,
                output_path: req.output_path.clone(),
                output_text: (!req.dry_run && req.input_path.is_none())
                    .then(|| "formatted text".to_owned()),
                total_clusters: 2,
                matched_clusters: 2,
                partial_clusters: 0,
                unmatched_markers: vec![],
                bibliography_inserted: req.include_bibliography && !req.dry_run,
            })
        }

        fn refresh_rich_citations(
            &self,
            _db: &dyn SqlBackend,
            req: &RefreshRichRequest,
        ) -> CoreResult<RefreshRichFormatted> {
            *self.seen_refresh.borrow_mut() = Some(req.clone());
            Ok(RefreshRichFormatted {
                plain: "refreshed plain".into(),
                html: "<p>refreshed html</p>".into(),
                citations_found: 2,
                unique_items: 2,
                unresolved: vec![],
                bibliography_updated: req.include_bibliography,
            })
        }
    }

    fn call_with_cite(
        cite: Option<&dyn BibliographyFormatter>,
        name: &str,
        args: Value,
    ) -> Result<(String, bool), String> {
        let db = RusqliteBackend::open_library(":memory:").map_err(|e| e.to_string())?;
        let opts = McpOptions {
            cite,
            ..Default::default()
        };
        let r = call_builtin_tool(&db, name, &args, &opts);
        Ok((r.content[0].text.clone(), r.is_error.unwrap_or(false)))
    }

    #[test]
    fn universal_citation_tools_registered_with_expected_annotations() {
        let defs = builtin_tool_defs();
        let by: HashMap<&str, &ToolDef> = defs.iter().map(|d| (d.name.as_str(), d)).collect();

        let cite = by["cite_cluster"];
        assert!(cite.annotations.read_only_hint);
        assert!(cite.annotations.idempotent_hint);
        assert!(!cite.annotations.destructive_hint);
        assert_eq!(cite.input_schema["required"], json!(["items"]));

        let scan = by["scan_document_citations"];
        assert!(!scan.annotations.destructive_hint);
        assert!(scan.annotations.idempotent_hint);

        let refresh = by["refresh_rich_citations"];
        assert!(refresh.annotations.read_only_hint);
        assert!(refresh.annotations.idempotent_hint);
        assert!(!refresh.annotations.destructive_hint);

        for name in [
            "cite_cluster",
            "scan_document_citations",
            "refresh_rich_citations",
        ] {
            assert!(BUILTIN_TOOL_NAMES.contains(&name), "missing {name}");
        }
    }

    #[test]
    fn cite_cluster_dispatches_aliases_and_validates_inputs() -> Result<(), String> {
        let fake = FakeUniversalFormatter::default();
        let (text, err) = call_with_cite(
            Some(&fake),
            "cite_cluster",
            json!({
                "items": [
                    { "key": "AAAAAAA1", "locator": "12", "label": "page", "prefix": "see " },
                    { "id": "BBBBBBB2", "suppress_author": true },
                    { "citekey": "smith2024", "author_only": true }
                ],
                "style": "apa",
                "locale": "en-GB",
                "latex_command": "\\parencite"
            }),
        )?;
        assert!(!err, "{text}");
        let seen = fake
            .seen_cluster
            .borrow()
            .clone()
            .ok_or_else(|| "cite_cluster formatter was not called".to_owned())?;
        assert_eq!(seen.format, "formatted");
        assert_eq!(seen.style.as_deref(), Some("apa"));
        assert_eq!(seen.locale.as_deref(), Some("en-GB"));
        assert_eq!(seen.latex_command.as_deref(), Some("\\parencite"));
        assert_eq!(seen.items.len(), 3);
        assert_eq!(seen.items[0].key_or_citekey, "AAAAAAA1");
        assert_eq!(seen.items[0].locator.as_deref(), Some("12"));
        assert_eq!(seen.items[1].key_or_citekey, "BBBBBBB2");
        assert!(seen.items[1].suppress_author);
        assert_eq!(seen.items[2].key_or_citekey, "smith2024");
        assert!(seen.items[2].author_only);

        let out: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        assert_eq!(out["format"], "formatted");
        assert!(
            out["zn_cite_href"]
                .as_str()
                .is_some_and(|s| s.starts_with("#zn-cite:v1:"))
        );

        for (bad_args, expected) in [
            (json!({}), "items must be an array"),
            (json!({ "items": [] }), "items must have between 1 and"),
            (
                json!({ "items": [{}] }),
                "items[0].key must be a non-empty string",
            ),
            (
                json!({ "items": [{ "key": "A" }], "format": "bibtex" }),
                "format must be one of:",
            ),
        ] {
            let guard = FakeUniversalFormatter::default();
            let (msg, is_err) = call_with_cite(Some(&guard), "cite_cluster", bad_args)?;
            assert!(is_err, "{msg}");
            assert!(msg.contains(expected), "{msg}");
            assert!(guard.seen_cluster.borrow().is_none());
        }

        let (def_msg, def_err) = call_with_cite(
            Some(&BibliographyOnly),
            "cite_cluster",
            json!({ "items": [{ "key": "AAAAAAA1" }] }),
        )?;
        assert!(def_err);
        assert!(
            def_msg.contains(CITE_RUNTIME_REQUIRED),
            "unexpected error: {def_msg}"
        );
        Ok(())
    }

    #[test]
    fn scan_document_citations_dispatches_and_validates_inputs() -> Result<(), String> {
        let fake = FakeUniversalFormatter::default();
        let (text, err) = call_with_cite(
            Some(&fake),
            "scan_document_citations",
            json!({
                "content": "See [@smith2020].",
                "kind": "markdown",
                "style": "vancouver",
                "include_bibliography": true,
                "dry_run": false
            }),
        )?;
        assert!(!err, "{text}");
        let seen = fake
            .seen_scan
            .borrow()
            .clone()
            .ok_or_else(|| "scan_document formatter was not called".to_owned())?;
        assert_eq!(seen.input_path, None);
        assert_eq!(seen.content.as_deref(), Some("See [@smith2020]."));
        assert_eq!(seen.kind.as_deref(), Some("markdown"));
        assert_eq!(seen.style.as_deref(), Some("vancouver"));
        assert!(seen.include_bibliography);
        assert!(!seen.in_place);
        assert!(!seen.dry_run);
        let out: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        assert_eq!(out["matched_clusters"], 2);
        assert_eq!(out["output_text"], "formatted text");

        for (bad_args, expected) in [
            (json!({}), "either input_path or content must be provided"),
            (
                json!({ "content": "   " }),
                "either input_path or content must be provided",
            ),
            (
                json!({ "content": "hi [@a]", "in_place": true }),
                "in_place requires input_path",
            ),
            (
                json!({ "content": "hi [@a]", "kind": "pdf" }),
                "kind must be one of:",
            ),
        ] {
            let guard = FakeUniversalFormatter::default();
            let (msg, is_err) = call_with_cite(Some(&guard), "scan_document_citations", bad_args)?;
            assert!(is_err, "{msg}");
            assert!(msg.contains(expected), "{msg}");
            assert!(guard.seen_scan.borrow().is_none());
        }

        // A scan cannot be turned into "write any text to any file".
        for bad_args in [
            json!({ "content": "calc", "output_path": "/home/a/Startup/run.bat" }),
            json!({ "content": "calc", "output_path": "/home/a/notes.md" }),
            json!({ "input_path": "/home/a/.ssh/id_rsa" }),
            json!({ "input_path": "/home/a/doc.md", "output_path": "/home/a/run.bat" }),
            json!({ "input_path": "/home/a/doc.md", "output_path": "/etc/doc.md" }),
            json!({ "input_path": "/home/a/doc.md", "output_path": "/home/a/x.bat:s.md" }),
            json!({ "input_path": "/home/a/doc.md", "output_path": "/home/a/o.md", "in_place": true }),
            json!({ "input_path": "/home/a/doc.docx", "kind": "markdown" }),
        ] {
            let guard = FakeUniversalFormatter::default();
            let (msg, is_err) =
                call_with_cite(Some(&guard), "scan_document_citations", bad_args.clone())?;
            assert!(is_err, "{bad_args}: {msg}");
            assert!(guard.seen_scan.borrow().is_none(), "{bad_args}");
        }
        let guard = FakeUniversalFormatter::default();
        let (msg, is_err) = call_with_cite(
            Some(&guard),
            "scan_document_citations",
            json!({ "input_path": "/home/a/doc.md", "output_path": "/home/a/doc cited.txt" }),
        )?;
        assert!(!is_err, "{msg}");

        let (def_msg, def_err) = call_with_cite(
            Some(&BibliographyOnly),
            "scan_document_citations",
            json!({ "content": "Hello [@smith2020]" }),
        )?;
        assert!(def_err);
        assert!(
            def_msg.contains(CITE_RUNTIME_REQUIRED),
            "unexpected error: {def_msg}"
        );
        Ok(())
    }

    #[test]
    fn refresh_rich_citations_dispatches_and_validates_inputs() -> Result<(), String> {
        let fake = FakeUniversalFormatter::default();
        let (text, err) = call_with_cite(
            Some(&fake),
            "refresh_rich_citations",
            json!({
                "html": "<p><a href=\"#zn-cite:v1:smith2020\">(Smith, 2020)</a></p>",
                "style": "vancouver",
                "include_bibliography": false
            }),
        )?;
        assert!(!err, "{text}");
        let seen = fake
            .seen_refresh
            .borrow()
            .clone()
            .ok_or_else(|| "refresh_rich_citations formatter was not called".to_owned())?;
        assert_eq!(seen.plain, None);
        assert!(
            seen.html
                .as_deref()
                .is_some_and(|h| h.contains("#zn-cite:v1:"))
        );
        assert_eq!(seen.style.as_deref(), Some("vancouver"));
        assert!(!seen.include_bibliography);
        let out: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        assert_eq!(out["citations_found"], 2);
        assert_eq!(out["bibliography_updated"], false);

        for (bad_args, expected) in [
            (json!({}), "either plain or html must be provided"),
            (
                json!({ "plain": "  ", "html": "" }),
                "either plain or html must be provided",
            ),
            (
                json!({ "plain": "hi", "include_bibliography": "yes" }),
                "include_bibliography must be a boolean",
            ),
        ] {
            let guard = FakeUniversalFormatter::default();
            let (msg, is_err) = call_with_cite(Some(&guard), "refresh_rich_citations", bad_args)?;
            assert!(is_err, "{msg}");
            assert!(msg.contains(expected), "{msg}");
            assert!(guard.seen_refresh.borrow().is_none());
        }

        let (def_msg, def_err) = call_with_cite(
            Some(&BibliographyOnly),
            "refresh_rich_citations",
            json!({ "plain": "Hello [@smith2020]" }),
        )?;
        assert!(def_err);
        assert!(
            def_msg.contains(CITE_RUNTIME_REQUIRED),
            "unexpected error: {def_msg}"
        );
        Ok(())
    }
}
