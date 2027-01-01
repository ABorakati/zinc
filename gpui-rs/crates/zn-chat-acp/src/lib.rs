//! Standalone ACP (Agent Client Protocol) client and generic installed-agent
//! subprocess runner built on the official `agent-client-protocol` Rust SDK
//! (`default-features = false`, no SDK subprocess launcher, no OS sandbox).
//!
//! Callers explicitly configure an installed agent executable via
//! [`AcpCommandSpec`] (`executable`, `argv`, `env_overrides`, `cwd`). The
//! runner launches it directly without a shell and never executes registry
//! strings automatically. Credentials and sign-in stay entirely inside the
//! official unmodified agent; [`build_auth_guidance`] provides plain-language
//! login instructions without ever reading, storing, or forwarding tokens.

#![deny(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::dbg_macro)]

pub mod client;
pub mod error;
pub mod helper;
pub mod policy;
pub mod question;
pub mod runner;
pub mod types;
pub mod worker;

pub use client::{
    AcpCancelHandle, AcpClient, AcpSessionHandle, PermissionHandler, connect_with_byte_streams,
};
pub use error::{AcpError, AcpResult};
pub use helper::{Helper, HelperError, KeptChats};
pub use policy::{
    AuthGuidance, AuthKind, ClientCapabilityGrants, McpCompatibility, McpUnsupportedEntry,
    PermissionPolicy, RedactedSecret, assess_mcp_compatibility, build_auth_guidance,
    filter_auth_methods, summarize_auth_methods,
};
pub use question::{
    Question, QuestionAnswer, QuestionField, QuestionFieldKind, QuestionOption, QuestionRefusal,
    TextFormat, parse_question,
};
pub use runner::{
    AcpCommandSpec, AcpProcess, ProcessStdin, ProcessStdout, StderrTail, check_starts,
};
pub use types::{
    AgentCapabilitiesSummary, AuthMethodSummary, ClientConfig, ConfigChoiceSummary,
    ConfigOptionKindSummary, ConfigOptionSummary, McpCapabilitiesSummary, McpEnforcement,
    McpServerSpec, ModelOptionSummary, PermissionDecision, PermissionOptionKindSummary,
    PermissionOptionSummary, PromptCapabilitiesSummary, PromptPart, ReplayedMessage, StoredSession, SessionCapabilitiesSummary,
    SessionConfigValue, SessionEvent, SessionModeSummary, SessionModesSummary, ShutdownReport,
    extract_model_options, path_to_file_uri,
};
pub use worker::{
    AUTH_TIMEOUT, SessionCommand, SessionEventReceiver, SessionLaunchConfig, SessionWorkerHandle,
    spawn_session_worker, spawn_session_worker_with_streams,
};
