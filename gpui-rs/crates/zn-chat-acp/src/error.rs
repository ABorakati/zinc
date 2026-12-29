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
            message: err.message,
        }
    }
}
