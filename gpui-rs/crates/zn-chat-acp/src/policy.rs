use std::collections::BTreeMap;
use std::fmt;

use agent_client_protocol::v1::schema::{AuthMethod, AuthMethodAgent};

use crate::types::{AgentCapabilitiesSummary, AuthMethodSummary, McpServerSpec};

/// Wrapper for caller-supplied scoped MCP secret values (such as HTTP headers
/// or stdio env values) that redacts content in `Debug` and `Display` output.
///
/// This type is never used to hold or forward agent sign-in credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RedactedSecret([REDACTED])")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// High-level classification of an advertised ACP `AuthMethod` derived solely
/// from the official protocol schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    /// Agent handles authentication itself via its official ACP `authenticate`
    /// flow or existing local session.
    AgentAuthenticate,
    /// Client runs the agent's own program with its `args` and `env` in a
    /// visible terminal window of the OS.
    TerminalInteractive,
    /// Authentication requires setting an API key in an environment variable
    /// outside Zinc.
    EnvVar,
    /// Unknown future variant from a newer schema.
    Unknown,
}

/// Plain-language login guidance for a single advertised authentication method.
/// Zinc never collects, inspects, stores, or proxies agent tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthGuidance {
    pub method_id: String,
    pub name: String,
    pub description: Option<String>,
    pub kind: AuthKind,
    pub user_action: String,
    /// Always `false`: Zinc delegates sign-in to the official agent itself.
    pub handles_credentials: bool,
}

/// Explicit client capability grants advertised during ACP `initialize`.
/// Defaults to denying filesystem read, filesystem write, and terminal access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientCapabilityGrants {
    pub allow_fs_read: bool,
    pub allow_fs_write: bool,
    pub allow_terminal: bool,
}

impl Default for ClientCapabilityGrants {
    fn default() -> Self {
        Self::deny_all()
    }
}

impl ClientCapabilityGrants {
    /// Deny all client-side filesystem and terminal capabilities.
    pub const fn deny_all() -> Self {
        Self {
            allow_fs_read: false,
            allow_fs_write: false,
            allow_terminal: false,
        }
    }
}

/// Policy controlling how the session worker handles incoming
/// `session/request_permission` requests from the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PermissionPolicy {
    /// Default-deny: immediately cancel every permission request unless the
    /// host explicitly switches to interactive approval.
    #[default]
    DenyAll,
    /// Forward permission requests to the host over the event channel and wait
    /// non-blockingly for `SessionCommand::RespondPermission`. Requests that
    /// time out, receive an invalid option ID, or are active during cancel or
    /// shutdown fail closed to `Cancelled`.
    AskHost,
}

/// Compatibility report comparing requested MCP servers against the agent's
/// advertised `agentCapabilities.mcpCapabilities`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpCompatibility {
    pub supported: Vec<String>,
    pub unsupported: Vec<McpUnsupportedEntry>,
}

impl McpCompatibility {
    pub fn is_fully_supported(&self) -> bool {
        self.unsupported.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpUnsupportedEntry {
    pub name: String,
    pub transport: &'static str,
    pub reason: String,
}

/// Summarize official ACP `AuthMethod` values without per-agent branching.
pub fn summarize_auth_methods(methods: &[AuthMethod]) -> Vec<AuthMethodSummary> {
    methods
        .iter()
        .map(|m| match m {
            AuthMethod::Agent(a) => AuthMethodSummary {
                id: a.id.0.to_string(),
                name: a.name.clone(),
                description: a.description.clone(),
                kind: if is_env_var_auth(a) {
                    AuthKind::EnvVar
                } else {
                    AuthKind::AgentAuthenticate
                },
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            AuthMethod::Terminal(t) => AuthMethodSummary {
                id: t.id.0.to_string(),
                name: t.name.clone(),
                description: t.description.clone(),
                kind: AuthKind::TerminalInteractive,
                args: t.args.clone(),
                env: t.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            },
            _ => AuthMethodSummary {
                id: "unknown".to_string(),
                name: "Unknown authentication method".to_string(),
                description: None,
                kind: AuthKind::Unknown,
                args: Vec::new(),
                env: BTreeMap::new(),
            },
        })
        .collect()
}

fn is_env_var_auth(method: &AuthMethodAgent) -> bool {
    if let Some(meta) = method.meta.as_ref() {
        if meta.get("type").and_then(serde_json::Value::as_str) == Some("env_var")
            || meta.contains_key("envVar")
            || meta.contains_key("vars")
        {
            return true;
        }
    }
    let id = method.id.0.to_ascii_lowercase();
    id == "api_key"
        || id == "api-key"
        || id == "env_var"
        || id == "env-var"
        || id.ends_with("_api_key")
        || id.ends_with("-api-key")
}

/// Filters out API-key / environment-variable methods unless they are the only
/// ones advertised. When they are the only ones, returns an empty method list
/// and a plain-language message explaining what the user needs to set outside
/// Zinc.
pub fn filter_auth_methods(methods: &[AuthMethodSummary]) -> (Vec<AuthMethodSummary>, Option<String>) {
    let interactive: Vec<AuthMethodSummary> = methods
        .iter()
        .filter(|m| m.kind != AuthKind::EnvVar)
        .cloned()
        .collect();
    if !interactive.is_empty() {
        return (interactive, None);
    }
    if methods.is_empty() {
        return (Vec::new(), None);
    }
    let names = methods
        .iter()
        .map(|m| match &m.description {
            Some(desc) if !desc.trim().is_empty() => format!("{} ({})", m.name, desc.trim()),
            _ => m.name.clone(),
        })
        .collect::<Vec<_>>()
        .join("; ");
    let message = format!(
        "This assistant signs in with an API key set in your environment: {names}. Set it outside Zinc, then connect again."
    );
    (Vec::new(), Some(message))
}

/// Convert advertised ACP authentication methods into user-facing login
/// guidance without ever requesting, inspecting, or storing credentials.
pub fn build_auth_guidance(methods: &[AuthMethodSummary]) -> Vec<AuthGuidance> {
    methods
        .iter()
        .map(|m| {
            let user_action = match m.kind {
                AuthKind::AgentAuthenticate => format!(
                    "Sign in directly through the agent using \"{}\" (Zinc does not ask for, read, or store your tokens).",
                    m.name
                ),
                AuthKind::TerminalInteractive => format!(
                    "Run the agent's own login command in your terminal to complete \"{}\", then reconnect (Zinc does not handle your sign-in tokens).",
                    m.name
                ),
                AuthKind::EnvVar => format!(
                    "Set the API key environment variable required by \"{}\" outside Zinc, then reconnect (Zinc does not ask for, read, or store your keys).",
                    m.name
                ),
                AuthKind::Unknown => format!(
                    "Complete sign-in directly in the agent for \"{}\" (unrecognized ACP auth method; Zinc does not handle credentials).",
                    m.name
                ),
            };
            AuthGuidance {
                method_id: m.id.clone(),
                name: m.name.clone(),
                description: m.description.clone(),
                kind: m.kind,
                user_action,
                handles_credentials: false,
            }
        })
        .collect()
}

/// Check requested MCP servers against the agent's advertised capabilities.
/// Stdio MCP is always allowed by the ACP protocol itself; HTTP and SSE require
/// the matching capability flag.
pub fn assess_mcp_compatibility(
    caps: &AgentCapabilitiesSummary,
    requested: &[McpServerSpec],
) -> McpCompatibility {
    let mut supported = Vec::new();
    let mut unsupported = Vec::new();

    for srv in requested {
        match srv {
            McpServerSpec::Http { name, .. } => {
                if caps.mcp_capabilities.http {
                    supported.push(name.clone());
                } else {
                    unsupported.push(McpUnsupportedEntry {
                        name: name.clone(),
                        transport: "http",
                        reason: "agent advertised mcpCapabilities.http = false".to_string(),
                    });
                }
            }
            McpServerSpec::Sse { name, .. } => {
                if caps.mcp_capabilities.sse {
                    supported.push(name.clone());
                } else {
                    unsupported.push(McpUnsupportedEntry {
                        name: name.clone(),
                        transport: "sse",
                        reason: "agent advertised mcpCapabilities.sse = false".to_string(),
                    });
                }
            }
            McpServerSpec::Stdio { name, .. } => {
                supported.push(name.clone());
            }
        }
    }

    McpCompatibility {
        supported,
        unsupported,
    }
}
