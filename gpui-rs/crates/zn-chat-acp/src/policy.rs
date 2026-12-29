use std::fmt;

use agent_client_protocol::v1::schema::AuthMethod;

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
    /// User runs the agent's own interactive terminal login flow outside Zinc.
    TerminalInteractive,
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
                kind: AuthKind::AgentAuthenticate,
            },
            AuthMethod::Terminal(t) => AuthMethodSummary {
                id: t.id.0.to_string(),
                name: t.name.clone(),
                description: t.description.clone(),
                kind: AuthKind::TerminalInteractive,
            },
            _ => AuthMethodSummary {
                id: "unknown".to_string(),
                name: "Unknown authentication method".to_string(),
                description: None,
                kind: AuthKind::Unknown,
            },
        })
        .collect()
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
