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
}
