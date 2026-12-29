//! Error types for the source-scoped chat session broker.
//!
//! All variants produce safe, non-leaking messages suitable for untrusted
//! callers: internal filesystem paths, tokens, secrets, and out-of-scope
//! identifiers are never echoed in error strings.

use thiserror::Error;

/// Errors returned by [`crate::ChatBroker`], scope validators, and pipe framing.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BrokerError {
    /// Missing, malformed, or unknown session bearer token.
    #[error("authentication failed")]
    Unauthorized,

    /// Host authority handle is missing or does not belong to this broker instance.
    #[error("trusted host authority required")]
    InvalidAuthority,

    /// Session has not been activated yet (still pending host activation).
    #[error("session is pending activation")]
    SessionPending,

    /// Session was explicitly revoked by the trusted host.
    #[error("session has been revoked")]
    SessionRevoked,

    /// Session was closed by the trusted host.
    #[error("session is closed")]
    SessionClosed,

    /// Session TTL has elapsed.
    #[error("session has expired")]
    SessionExpired,

    /// Requested MCP method is not permitted on the broker boundary.
    #[error("method denied")]
    MethodDenied,

    /// Requested tool is unknown or not permitted by the broker allowlist or session scope.
    #[error("tool denied")]
    ToolDenied,

    /// Requested library, item, or attachment is outside the session scope.
    #[error("resource outside session scope")]
    ScopeDenied,

    /// Host read response contained data outside the session scope or failed integrity checks.
    #[error("scope leakage blocked")]
    ScopeLeakageDetected,

    /// Caller supplied a forbidden field (e.g. path, token, or unknown parameter).
    #[error("invalid argument: {0}")]
    InvalidArgument(&'static str),

    /// Input exceeded configured safety bounds.
    #[error("input limit exceeded: {0}")]
    LimitExceeded(&'static str),

    /// Session scope configuration is invalid or insecure (e.g. contains forbidden secrets).
    #[error("invalid scope configuration: {0}")]
    InvalidConfig(&'static str),

    /// Proposal could not be found (or belongs to another session).
    #[error("proposal not found")]
    ProposalNotFound,

    /// Proposal must be approved by the trusted host before commit.
    #[error("trusted host approval required")]
    ApprovalRequired,

    /// Proposal was already committed or is currently committing (one-shot guard).
    #[error("proposal already committed")]
    ProposalAlreadyCommitted,

    /// Proposal digest did not match the immutable stored proposal.
    #[error("proposal digest mismatch")]
    DigestMismatch,

    /// Proposal cannot transition from its current state to the requested state.
    #[error("invalid proposal state transition")]
    InvalidProposalTransition,

    /// Resource version changed since the proposal was created or approved.
    #[error("resource version is stale")]
    StaleVersion,

    /// Target resource was not found by the host.
    #[error("resource not found")]
    ResourceNotFound,

    /// Host adapter denied or failed the operation.
    #[error("host operation failed: {0}")]
    HostFailed(String),

    /// Broker internal lock was poisoned.
    #[error("broker state unavailable")]
    LockPoisoned,

    /// Cryptographic random number generation failed.
    #[error("random generator unavailable")]
    RngUnavailable,

    /// Pipe read/write transport error.
    #[error("transport error: {0}")]
    Transport(String),
}

impl BrokerError {
    /// Stable JSON-RPC error code for untrusted MCP callers.
    pub fn jsonrpc_code(&self) -> i64 {
        match self {
            Self::Unauthorized
            | Self::InvalidAuthority
            | Self::SessionPending
            | Self::SessionRevoked
            | Self::SessionClosed
            | Self::SessionExpired => -32001,
            Self::MethodDenied => -32601,
            Self::ToolDenied
            | Self::ScopeDenied
            | Self::ScopeLeakageDetected
            | Self::ApprovalRequired => -32003,
            Self::InvalidArgument(_) | Self::LimitExceeded(_) | Self::InvalidConfig(_) => -32602,
            Self::StaleVersion | Self::DigestMismatch | Self::ProposalAlreadyCommitted => -32009,
            Self::ProposalNotFound | Self::ResourceNotFound => -32004,
            Self::InvalidProposalTransition => -32009,
            Self::HostFailed(_)
            | Self::LockPoisoned
            | Self::RngUnavailable
            | Self::Transport(_) => -32000,
        }
    }
}
