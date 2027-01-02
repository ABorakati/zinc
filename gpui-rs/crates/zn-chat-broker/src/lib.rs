//! Source-scoped MCP session broker for Zinc chat.
//!
//! This crate is the standalone Wave 1 authority boundary between untrusted
//! agent/plugin processes and Zinc's trusted host library. It accepts caller
//! pipes only (`serve_session_reader_writer` / `handle_mcp_jsonrpc`) — process
//! launching and sandboxing belong exclusively to platform supervisors.
//!
//! - **Closed MCP surface**: `tools/list` and `tools/call` allow only
//!   explicitly granted scoped read tools and immutable proposal tools.
//!   Direct writes, `get_file_path`, plugin tools, admin methods, and unknown
//!   tools are unconditionally denied.
//! - **Strict positive typed projections**: Host reads return closed typed
//!   structs (never arbitrary `serde_json::Value`). Broker-projected outputs
//!   omit paths, tokens, unknown fields, and out-of-scope search totals, and
//!   fail closed on library/target/variant mismatches.
//! - **Host-only approval & one-shot commit**: Approval, rejection, revocation
//!   (including pending sessions), and commit require an unforgeable
//!   [`HostAuthority`] bound to this broker instance. Commits verify digest,
//!   liveliness, and resource version with an atomic one-shot guard.

pub mod adapter;
pub mod broker;
pub mod error;
pub mod evidence;
pub mod host;
pub mod library_tools;
pub mod paper_tools;
mod phrase;
pub mod plugin_tools;
pub mod policy;
pub mod proposal;
pub mod sanitize;
pub mod scope;
pub mod service;
pub mod token;
pub mod transport;

pub use zn_db::db::attachments::{get_attachment_with_base, main_file};
pub use zn_db::db::libraries::USER_LIBRARY;
pub use adapter::{
    DEFAULT_BROKER_ORIGIN, LibraryExecutor, LinkedBaseDir, MAX_NOTE_SUMMARY_CHARS, MAX_PASSAGE_LINE_MAPPINGS,
    PdfBackend, QueryEmbedder, SEMANTIC_OFF_NOTICE, SingleConnDb, ZincAdapterConfig,
    ZincHostAdapter, exec_on, format_note_preview,
};
pub use broker::{
    BROKER_SERVER_NAME, BROKER_SERVER_VERSION, BrokerConfig, ChatBroker, CommitResult,
    RevocationReport, SessionHandle, SessionState,
};
pub use error::BrokerError;
pub use evidence::{
    CitationLocator, CitationRef, EVIDENCE_PREFIX, EvidenceRef, MAX_LINE_NUMBER, MAX_LINE_RANGE,
    PAGE_FRAGMENT, annotation_page_number, split_fulltext_pages,
};
pub use host::{
    AnnotationProjection, AnnotationsProjection, AttachmentSummaryProjection, CommitOutcome,
    CommitRequest, CreatorProjection, FulltextProjection, HostCommitPort, HostError, HostReadOutput,
    HostReadPort, ItemProjection, LibraryKeys, MappedPassageLines, NoteSummaryProjection, PaperFigureProjection,
    PaperFigureSummaryProjection, PaperFindHitProjection, PaperFindProjection,
    PaperLineProjection, PaperReadProjection, PaperSectionProjection, PassageHitProjection,
    PassagesSearchProjection, PdfInspectProjection, PdfOutlineEntry, PdfPageImageProjection,
    ReadPaperRequest, ResourceLookup, ResolvedResource, ScopedReadRequest, SearchHitKind,
    SearchHitProjection, SearchProjection,
};
pub use host::{PlaceRequest, SpeechFrom, SpeechPlace};
pub use library_tools::{AgentFileQuestion, ChangeQueue, LibraryTools, WAIT_TOOL, WaitingChange, change_to_allow};
pub use paper_tools::{Describer, Looked, PaperReading, PaperSessions, ReadingVoice};
pub use phrase::Phrase;
pub use plugin_tools::{PluginCall, PluginTool, PluginTools};
pub use policy::{
    MAX_FIGURE_LABEL_LEN, MAX_PAPER_CHARS, MAX_PAPER_FIND_LIMIT, MAX_PAPER_LINE_NUM,
    MAX_PAPER_LINES, ProposalKind, ReadTool, ToolId, list_tools_for_scope, parse_tool_name,
};
pub use proposal::{
    ProposalAction, ProposalDigest, ProposalId, ProposalSnapshot, ProposalStatus,
};
pub use sanitize::{UNTRUSTED_META_KEY, untrusted_meta};
pub use scope::{
    AttachmentKey, ItemKey, LibraryAccess, LibraryId, ResourceTarget, ResourceVersion, SessionScope,
};
pub use service::{ActiveChatSession, ZincChatBrokerService};
pub use token::{HostAuthority, SessionId, SessionToken};
pub use transport::{
    LoopbackMcpServer, LoopbackTransportConfig, MCP_ENDPOINT_PATH, StdioSessionBridge,
};
