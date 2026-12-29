use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::AgentCommand;
use crate::acquire::probe_local_adapter_root;
use crate::path_probe::{find_first_executable, is_script_shim};

/// Known upstream ACP-capable or adapter-backed agents, in discovery priority
/// order (Claude Code, Codex, then Antigravity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentId {
    ClaudeCode,
    Codex,
    Antigravity,
}

/// Static upstream metadata for a known agent and its ACP launch requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentDescriptor {
    pub id: AgentId,
    /// Identifier in the official ACP Registry (`registry.json`).
    pub registry_id: &'static str,
    pub display_name: &'static str,
    /// ACP-speaking adapter executable names checked on `PATH`. Empty when the
    /// CLI speaks ACP natively.
    pub adapter_executables: &'static [&'static str],
    /// Underlying CLI executable names checked on `PATH`.
    pub cli_executables: &'static [&'static str],
    /// Arguments passed when launching a natively ACP-speaking CLI.
    pub native_acp_args: &'static [&'static str],
    /// Documented upstream environment variable for pointing an official ACP
    /// adapter at an existing local CLI binary. `discover()` always sets it when
    /// the CLI is installed, so the adapter runs the user's own installation and
    /// not a second copy that came with the adapter.
    pub cli_path_env_var: Option<&'static str>,
    /// Official npm package name for the ACP adapter, when one is required.
    pub official_adapter_package: Option<&'static str>,
    /// Maintained upstream releases/documentation URL for user browsing.
    pub browse_url: Option<&'static str>,
    /// Supported upstream interactive sign-in workflow.
    pub login_workflow: &'static str,
    /// Upstream Terms of Service boundary summary.
    pub tos_note: &'static str,
}

/// Priority-ordered catalog of supported upstream agents.
pub const KNOWN_AGENTS: &[AgentDescriptor] = &[
    AgentDescriptor {
        id: AgentId::ClaudeCode,
        registry_id: "claude-acp",
        display_name: "Claude Code",
        adapter_executables: &["claude-agent-acp", "claude-code-acp"],
        cli_executables: &["claude"],
        native_acp_args: &[],
        cli_path_env_var: Some("CLAUDE_CODE_EXECUTABLE"),
        official_adapter_package: Some("@agentclientprotocol/claude-agent-acp"),
        browse_url: Some("https://github.com/agentclientprotocol/claude-agent-acp/releases"),
        login_workflow: "Sign in via the official `claude` CLI (interactive login / existing installation) or API key env var through the official ACP adapter.",
        tos_note: "Consumer claude.ai subscriptions are for ordinary individual use only; third-party products or shared services require Anthropic API keys via the Console.",
    },
    AgentDescriptor {
        id: AgentId::Codex,
        registry_id: "codex-acp",
        display_name: "Codex",
        adapter_executables: &["codex-acp"],
        cli_executables: &["codex"],
        native_acp_args: &[],
        cli_path_env_var: Some("CODEX_PATH"),
        official_adapter_package: Some("@agentclientprotocol/codex-acp"),
        browse_url: Some("https://github.com/agentclientprotocol/codex-acp/releases"),
        login_workflow: "Run `codex login` (browser ChatGPT OAuth or `--device-auth`), or authenticate with `CODEX_API_KEY` / `OPENAI_API_KEY`.",
        tos_note: "Use an unmodified Codex runtime; do not share, proxy, or resell ChatGPT subscription access, and use API keys for automated or multi-tenant workloads.",
    },
    AgentDescriptor {
        id: AgentId::Antigravity,
        registry_id: "antigravity-acp",
        display_name: "Antigravity",
        adapter_executables: &[],
        cli_executables: &["agy"],
        native_acp_args: &["acp"],
        cli_path_env_var: None,
        official_adapter_package: None,
        browse_url: Some("https://antigravity.google"),
        login_workflow: "Run `agy acp --login` interactively for Google OAuth (ACP terminal auth).",
        tos_note: "Run unmodified `agy acp` directly for interactive single-user development; do not extract OAuth tokens, spoof headers, proxy inference, or wrap consumer OAuth in a custom agent loop.",
    },
];

/// Look up static metadata for a known [`AgentId`].
pub fn descriptor_for(id: AgentId) -> &'static AgentDescriptor {
    KNOWN_AGENTS
        .iter()
        .find(|d| d.id == id)
        .expect("all AgentId variants exist in KNOWN_AGENTS")
}

/// Availability state for a discovered or configured agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AgentAvailability {
    /// An already-installed executable capable of speaking ACP is ready to run.
    Ready {
        command: AgentCommand,
        underlying_cli: Option<PathBuf>,
        is_script_shim: bool,
        env_override_used: Option<String>,
    },
    /// The underlying CLI is installed, but its required official ACP adapter
    /// is missing from `PATH` (and any explicitly supplied user-local adapter
    /// directory). Fails closed (not emitted by `discover()`).
    MissingAdapter {
        cli_path: PathBuf,
        expected_adapters: Vec<String>,
        adapter_package: Option<String>,
        cli_path_env_var: Option<String>,
        browse_url: Option<String>,
        action: String,
    },
    /// Neither the agent nor its adapter was found on `PATH`.
    NotInstalled {
        expected_executables: Vec<String>,
        action: String,
    },
    /// A user-supplied custom agent entry failed safety validation.
    InvalidCustomConfig { reason: String },
}

/// Discovery status record for one known or user-configured agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub name: String,
    pub registry_id: Option<String>,
    pub availability: AgentAvailability,
    pub login_workflow: Option<String>,
    pub tos_note: Option<String>,
}

impl AgentStatus {
    /// Returns `true` when this agent has a validated, runnable ACP command.
    pub fn is_ready(&self) -> bool {
        matches!(self.availability, AgentAvailability::Ready { .. })
    }

    /// Returns the runnable [`AgentCommand`] if ready.
    pub fn command(&self) -> Option<&AgentCommand> {
        match &self.availability {
            AgentAvailability::Ready { command, .. } => Some(command),
            _ => None,
        }
    }

    /// Returns a maintained upstream URL the user may open manually when an
    /// adapter is missing.
    pub fn browse_url(&self) -> Option<&str> {
        match &self.availability {
            AgentAvailability::MissingAdapter { browse_url, .. } => browse_url.as_deref(),
            _ => None,
        }
    }

    /// Plain-language actionable summary suitable for displaying to a user.
    pub fn summary(&self) -> String {
        match &self.availability {
            AgentAvailability::Ready {
                command,
                is_script_shim,
                env_override_used,
                ..
            } => {
                let mut parts = vec![format!(
                    "{} is ready ({})",
                    self.name,
                    command.executable.display()
                )];
                if let Some(var) = env_override_used {
                    parts.push(format!("reusing existing CLI via {var}"));
                }
                if *is_script_shim {
                    parts.push("Windows command shim (.cmd/.bat)".to_owned());
                }
                parts.join("; ")
            }
            AgentAvailability::MissingAdapter { action, .. } => action.clone(),
            AgentAvailability::NotInstalled { action, .. } => action.clone(),
            AgentAvailability::InvalidCustomConfig { reason } => {
                format!("Custom agent `{}` rejected: {reason}", self.name)
            }
        }
    }
}

/// Full output of a discovery pass, preserving both runnable commands and
/// actionable missing-adapter / not-installed statuses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub statuses: Vec<AgentStatus>,
}

impl DiscoveryReport {
    /// Extract all runnable ACP commands in priority order.
    pub fn commands(&self) -> Vec<AgentCommand> {
        self.statuses
            .iter()
            .filter_map(AgentStatus::command)
            .cloned()
            .collect()
    }

    /// Status entries for agents that are ready to launch.
    pub fn ready_agents(&self) -> Vec<&AgentStatus> {
        self.statuses.iter().filter(|s| s.is_ready()).collect()
    }

    /// Alias emphasizing agents ready with no global install required.
    pub fn working_agents(&self) -> Vec<&AgentStatus> {
        self.ready_agents()
    }

    /// Status entries where a CLI is installed but its required ACP adapter is missing.
    pub fn missing_adapters(&self) -> Vec<&AgentStatus> {
        self.statuses
            .iter()
            .filter(|s| matches!(s.availability, AgentAvailability::MissingAdapter { .. }))
            .collect()
    }
}

pub(crate) fn probe_known_agent(
    descriptor: &AgentDescriptor,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
    local_adapters_root: Option<&Path>,
) -> AgentStatus {
    let cli_path = find_first_executable(descriptor.cli_executables, path, pathext);

    let availability = if !descriptor.adapter_executables.is_empty() {
        let adapter =
            find_first_executable(descriptor.adapter_executables, path, pathext).or_else(|| {
                local_adapters_root.and_then(|root| probe_local_adapter_root(descriptor, root))
            });
        match adapter {
            Some(adapter_path) => {
                let mut env = BTreeMap::new();
                let mut env_override_used = None;
                if let (Some(var), Some(cli)) = (descriptor.cli_path_env_var, cli_path.as_ref()) {
                    env.insert(var.to_owned(), cli.display().to_string());
                    env_override_used = Some(var.to_owned());
                }
                let is_shim = is_script_shim(&adapter_path);
                AgentAvailability::Ready {
                    command: AgentCommand {
                        name: descriptor.display_name.to_owned(),
                        executable: adapter_path,
                        args: Vec::new(),
                        env,
                    },
                    underlying_cli: cli_path,
                    is_script_shim: is_shim,
                    env_override_used,
                }
            }
            None => match cli_path {
                Some(found_cli) => {
                    let expected_adapters: Vec<String> = descriptor
                        .adapter_executables
                        .iter()
                        .map(|s| (*s).to_owned())
                        .collect();
                    let pkg = descriptor.official_adapter_package.map(str::to_owned);
                    let env_var = descriptor.cli_path_env_var.map(str::to_owned);
                    let browse_url = descriptor.browse_url.map(str::to_owned);
                    let pkg_hint = pkg
                        .as_deref()
                        .map(|p| format!(" (official package: {p})"))
                        .unwrap_or_default();
                    let env_hint = env_var
                        .as_deref()
                        .map(|v| format!("; set {v} to reuse this CLI"))
                        .unwrap_or_default();
                    let browse_hint = browse_url
                        .as_deref()
                        .map(|u| format!(" Upstream releases: {u}"))
                        .unwrap_or_default();
                    let action = format!(
                        "{} CLI was found at {}, but no ACP adapter ({}) is installed on PATH{pkg_hint}. Opt in to a user-local copy or browse upstream manually{env_hint}.{browse_hint}",
                        descriptor.display_name,
                        found_cli.display(),
                        expected_adapters.join(" or "),
                    );
                    AgentAvailability::MissingAdapter {
                        cli_path: found_cli,
                        expected_adapters,
                        adapter_package: pkg,
                        cli_path_env_var: env_var,
                        browse_url,
                        action,
                    }
                }
                None => {
                    let expected: Vec<String> = descriptor
                        .adapter_executables
                        .iter()
                        .chain(descriptor.cli_executables.iter())
                        .map(|s| (*s).to_owned())
                        .collect();
                    AgentAvailability::NotInstalled {
                        action: format!(
                            "{} is not installed (expected {} on PATH).",
                            descriptor.display_name,
                            expected.join(" or "),
                        ),
                        expected_executables: expected,
                    }
                }
            },
        }
    } else {
        match cli_path {
            Some(found_cli) => {
                let is_shim = is_script_shim(&found_cli);
                AgentAvailability::Ready {
                    command: AgentCommand {
                        name: descriptor.display_name.to_owned(),
                        executable: found_cli,
                        args: descriptor
                            .native_acp_args
                            .iter()
                            .map(|s| (*s).to_owned())
                            .collect(),
                        env: BTreeMap::new(),
                    },
                    underlying_cli: None,
                    is_script_shim: is_shim,
                    env_override_used: None,
                }
            }
            None => {
                let expected: Vec<String> = descriptor
                    .cli_executables
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
                AgentAvailability::NotInstalled {
                    action: format!(
                        "{} is not installed (expected {} on PATH).",
                        descriptor.display_name,
                        expected.join(" or "),
                    ),
                    expected_executables: expected,
                }
            }
        }
    };

    AgentStatus {
        name: descriptor.display_name.to_owned(),
        registry_id: Some(descriptor.registry_id.to_owned()),
        availability,
        login_workflow: Some(descriptor.login_workflow.to_owned()),
        tos_note: Some(descriptor.tos_note.to_owned()),
    }
}
