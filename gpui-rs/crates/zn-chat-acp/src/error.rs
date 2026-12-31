use thiserror::Error;

/// Convenience result alias for `zn-chat-acp`.
pub type AcpResult<T> = Result<T, AcpError>;

/// Errors returned by the standalone ACP client, command runner, and session
/// worker.
#[derive(Debug, Error)]
pub enum AcpError {
    #[error("ACP protocol error ({code}): {message}")]
    Protocol { code: i32, message: String },

    #[error("authentication required ({method_count} advertised method(s)): {message}")]
    AuthRequired {
        method_count: usize,
        message: String,
    },

    #[error("unsupported protocol version: negotiated {negotiated}, expected {expected}")]
    UnsupportedProtocolVersion {
        negotiated: String,
        expected: String,
    },

    #[error("unsupported MCP transport(s) requested: {details}")]
    UnsupportedMcpTransport { details: String },

    #[error("session cancelled")]
    Cancelled,

    #[error("transport closed unexpectedly")]
    TransportClosed,

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("failed to launch ACP agent process: {0}")]
    SpawnFailed(String),

    #[error("session worker channel closed")]
    WorkerClosed,

    #[error("process shutdown failed: {0}")]
    ShutdownFailed(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// What an assistant says went wrong. Some put it in `data.details` and give "Internal error"
/// as the message.
pub(crate) fn error_message(err: agent_client_protocol::Error) -> String {
    let details = err
        .data
        .as_ref()
        .and_then(|data| data.get("details"))
        .and_then(|details| details.as_str())
        .filter(|details| !details.trim().is_empty());
    match details {
        Some(details) if err.message == "Internal error" => details.to_owned(),
        _ => err.message,
    }
}

impl From<agent_client_protocol::Error> for AcpError {
    fn from(err: agent_client_protocol::Error) -> Self {
        let code = i32::from(err.code);
        if code == -32000 {
            return Self::AuthRequired {
                method_count: 0,
                message: err.message,
            };
        }
        Self::Protocol {
            code,
            message: error_message(err),
        }
    }
}
