use std::path::PathBuf;

use thiserror::Error;

/// Result alias for discovery, custom-agent validation, and registry parsing.
pub type DiscoveryResult<T> = Result<T, DiscoveryError>;

/// Errors returned when validating custom agent configurations or parsing ACP
/// registry metadata.
#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("agent name must not be empty")]
    EmptyName,

    #[error("agent name is invalid: {0}")]
    InvalidName(String),

    #[error("executable path must not be empty")]
    EmptyExecutable,

    #[error("executable path must be absolute: {0}")]
    RelativeExecutable(PathBuf),

    #[error("executable path contains invalid component or NUL byte: {0}")]
    InvalidExecutablePath(PathBuf),

    #[error("executable file not found: {0}")]
    MissingExecutable(PathBuf),

    #[error("executable path is not a regular file: {0}")]
    NotAFile(PathBuf),

    #[error("file is not an executable allowed for direct launch: {0}")]
    NotExecutable(PathBuf),

    #[error("too many arguments ({count}; max {max})")]
    TooManyArguments { count: usize, max: usize },

    #[error("argument rejected ({reason}): {arg}")]
    ForbiddenArgument { arg: String, reason: String },

    #[error("environment variable `{key}` rejected: {reason}")]
    InvalidEnv { key: String, reason: String },

    #[error("failed to parse ACP registry JSON: {0}")]
    RegistryParse(#[from] serde_json::Error),

    #[error("unsupported ACP registry schema version: {0}")]
    UnsupportedRegistryVersion(String),

    #[error("invalid ACP registry agent id `{0}`")]
    InvalidAgentId(String),

    #[error("invalid ACP registry sha256 checksum `{0}`")]
    InvalidSha256(String),

    #[error("ACP registry schema validation failed: {0}")]
    RegistrySchema(String),

    #[error("explicit user opt-in required before planning adapter acquisition for `{agent}`")]
    ConsentRequired { agent: String },

    #[error("adapter acquisition target must be a user-local directory, not a global/system path: {0}")]
    GlobalInstallDirRejected(PathBuf),

    #[error("path `{candidate}` escapes user-local adapter directory `{base}`")]
    PathEscape { base: PathBuf, candidate: PathBuf },

    #[error("invalid relative command path in registry manifest: {0}")]
    InvalidRelativeCommand(String),

    #[error("registry binary for `{agent}` ({platform}) is missing a required sha256 checksum")]
    MissingSha256 { agent: String, platform: String },

    #[error("archive sha256 mismatch (expected {expected}, got {actual})")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("no binary distribution published for `{agent}` on platform `{platform}`")]
    UnsupportedPlatform { agent: String, platform: String },

    #[error("filesystem error at `{path}`: {message}")]
    Io { path: PathBuf, message: String },
}
