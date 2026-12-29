use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::AgentCommand;
use crate::error::{DiscoveryError, DiscoveryResult};
use crate::path_probe::is_valid_executable_file;

const MAX_NAME_LEN: usize = 128;
const MAX_ARGS: usize = 64;
const MAX_ARG_LEN: usize = 4096;

/// Environment variables blocked from custom agent overrides because they alter
/// dynamic loader resolution, shell interpretation, or command lookup.
const FORBIDDEN_ENV_KEYS: &[&str] = &[
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "COMSPEC",
    "PATHEXT",
    "PATH",
    "BASH_ENV",
    "PROMPT_COMMAND",
];

/// Environment variables whose values must point to a validated existing
/// absolute executable file when supplied explicitly by a user.
const PATH_CHECKED_ENV_KEYS: &[&str] = &["CLAUDE_CODE_EXECUTABLE", "CODEX_PATH"];

/// User-supplied custom executable configuration for an already-installed
/// ACP-speaking agent or official adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAgentConfig {
    pub name: String,
    pub executable: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Validate a user-supplied custom agent configuration and convert it into an
/// [`AgentCommand`]. Fails closed on relative paths, traversal segments,
/// missing/non-executable files, control characters, permission-bypass flags,
/// or unsafe environment overrides.
pub fn validate_custom_agent(config: &CustomAgentConfig) -> DiscoveryResult<AgentCommand> {
    let name = validate_name(&config.name)?;
    validate_executable_path(&config.executable)?;
    validate_args(&config.args)?;
    validate_env(&config.env)?;

    Ok(AgentCommand {
        name,
        executable: config.executable.clone(),
        args: config.args.clone(),
        env: config.env.clone(),
    })
}

fn validate_name(raw: &str) -> DiscoveryResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DiscoveryError::EmptyName);
    }
    if trimmed.len() > MAX_NAME_LEN {
        return Err(DiscoveryError::InvalidName(format!(
            "exceeds {MAX_NAME_LEN} bytes"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(DiscoveryError::InvalidName(
            "contains control characters".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_executable_path(path: &Path) -> DiscoveryResult<()> {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return Err(DiscoveryError::EmptyExecutable);
    }
    if path.to_string_lossy().contains('\0') {
        return Err(DiscoveryError::InvalidExecutablePath(path.to_path_buf()));
    }
    if !path.is_absolute() {
        return Err(DiscoveryError::RelativeExecutable(path.to_path_buf()));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(DiscoveryError::InvalidExecutablePath(path.to_path_buf()));
    }
    let meta = std::fs::metadata(path)
        .map_err(|_| DiscoveryError::MissingExecutable(path.to_path_buf()))?;
    if !meta.is_file() {
        return Err(DiscoveryError::NotAFile(path.to_path_buf()));
    }
    if !is_valid_executable_file(path, None) {
        return Err(DiscoveryError::NotExecutable(path.to_path_buf()));
    }
    Ok(())
}

fn validate_args(args: &[String]) -> DiscoveryResult<()> {
    if args.len() > MAX_ARGS {
        return Err(DiscoveryError::TooManyArguments {
            count: args.len(),
            max: MAX_ARGS,
        });
    }

    let mut prev_approval_mode = false;
    for arg in args {
        if arg.len() > MAX_ARG_LEN {
            return Err(DiscoveryError::ForbiddenArgument {
                arg: "<oversized>".to_owned(),
                reason: format!("exceeds {MAX_ARG_LEN} bytes"),
            });
        }
        if arg.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
            return Err(DiscoveryError::ForbiddenArgument {
                arg: "<control-char>".to_owned(),
                reason: "contains NUL or newline characters".to_owned(),
            });
        }
        if matches!(
            arg.as_str(),
            "--dangerously-skip-permissions"
                | "--allow-dangerously-skip-permissions"
                | "--yolo"
                | "-y"
                | "--approval-mode=yolo"
        ) {
            return Err(DiscoveryError::ForbiddenArgument {
                arg: arg.clone(),
                reason: "auto-approval / permission-bypass flag is not allowed".to_owned(),
            });
        }
        if prev_approval_mode && arg.eq_ignore_ascii_case("yolo") {
            return Err(DiscoveryError::ForbiddenArgument {
                arg: format!("--approval-mode {arg}"),
                reason: "auto-approval / permission-bypass flag is not allowed".to_owned(),
            });
        }
        prev_approval_mode = arg == "--approval-mode";
    }
    Ok(())
}

fn validate_env(env: &BTreeMap<String, String>) -> DiscoveryResult<()> {
    for (key, value) in env {
        if key.is_empty()
            || key.contains('=')
            || key.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(DiscoveryError::InvalidEnv {
                key: key.clone(),
                reason: "invalid environment variable name".to_owned(),
            });
        }
        if value.contains('\0') {
            return Err(DiscoveryError::InvalidEnv {
                key: key.clone(),
                reason: "value contains NUL byte".to_owned(),
            });
        }
        let upper = key.to_ascii_uppercase();
        if FORBIDDEN_ENV_KEYS.contains(&upper.as_str()) {
            return Err(DiscoveryError::InvalidEnv {
                key: key.clone(),
                reason: "override is blocked for safety".to_owned(),
            });
        }
        if PATH_CHECKED_ENV_KEYS.contains(&upper.as_str()) {
            validate_executable_path(Path::new(value)).map_err(|err| {
                DiscoveryError::InvalidEnv {
                    key: key.clone(),
                    reason: err.to_string(),
                }
            })?;
        }
    }
    Ok(())
}
