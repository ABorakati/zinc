use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AuthCapabilities, BooleanConfigOptionCapabilities, ClientCapabilities,
    ClientSessionCapabilities, SessionConfigOptionsCapabilities, ElicitationCapabilities, ElicitationFormCapabilities,
    FileSystemCapabilities, HttpHeader, InitializeResponse, McpServer, McpServerHttp, McpServerSse,
    McpServerStdio, PermissionOption, PermissionOptionKind,
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOptions, SessionModeState, StopReason,
};

use crate::policy::{
    AuthGuidance, AuthKind, ClientCapabilityGrants, PermissionPolicy, RedactedSecret,
    summarize_auth_methods,
};
use crate::question::{Question, QuestionAnswer, QuestionRefusal};

/// Configuration for initializing an ACP v1 client connection.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub name: String,
    pub version: String,
    pub capabilities: ClientCapabilityGrants,
    pub permission_policy: PermissionPolicy,
    pub mcp_enforcement: McpEnforcement,
    pub permission_timeout: Duration,
    pub shutdown_timeout: Duration,
    /// The host shows the assistant's questions: advertise form elicitation and emit
    /// [`SessionEvent::QuestionAsked`]. Only the background session worker asks them.
    pub questions: bool,
    /// `_meta` of `session/new`: options that one assistant reads and others ignore.
    pub session_meta: Option<serde_json::Map<String, serde_json::Value>>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            name: "zinc-chat-acp".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            capabilities: ClientCapabilityGrants::deny_all(),
            permission_policy: PermissionPolicy::DenyAll,
            mcp_enforcement: McpEnforcement::Strict,
            permission_timeout: Duration::from_secs(60),
            shutdown_timeout: Duration::from_secs(2),
            questions: false,
            session_meta: None,
        }
    }
}

impl ClientConfig {
    /// Build official ACP v1 `ClientCapabilities` from explicit grants
    /// (fs read/write and terminal strictly disabled by default).
    pub fn to_client_capabilities(&self) -> ClientCapabilities {
        self.to_client_capabilities_with_auth_terminal(false)
    }

    pub(crate) fn to_client_capabilities_with_auth_terminal(
        &self,
        allow_auth_terminal: bool,
    ) -> ClientCapabilities {
        let mut fs = FileSystemCapabilities::new();
        fs.read_text_file = self.capabilities.allow_fs_read;
        fs.write_text_file = self.capabilities.allow_fs_write;

        let mut caps = ClientCapabilities::new();
        caps.fs = fs;
        caps.terminal = self.capabilities.allow_terminal;
        caps.auth = AuthCapabilities::new().terminal(allow_auth_terminal);
        // Zinc draws switches, so an assistant may send on/off options.
        caps.session = Some(
            ClientSessionCapabilities::new().config_options(
                SessionConfigOptionsCapabilities::new()
                    .boolean(BooleanConfigOptionCapabilities::new()),
            ),
        );
        // Form mode only: no URL mode, so no assistant may ask to open a page.
        if self.questions {
            caps.elicitation =
                Some(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()));
        }
        caps
    }
}

/// Controls how requested MCP servers are validated against the agent's
/// advertised capabilities before sending `session/new`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpEnforcement {
    /// Fail closed before sending `session/new` if any requested MCP server
    /// uses a transport the agent does not advertise.
    Strict,
    /// Allow `session/new` even if a requested MCP transport is unsupported;
    /// callers should inspect `McpCompatibility` explicitly.
    PermissiveProtocolOnly,
}

/// Generic summary of an agent's advertised ACP `initialize` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCapabilitiesSummary {
    pub protocol_version: ProtocolVersion,
    pub agent_name: Option<String>,
    pub agent_title: Option<String>,
    pub agent_version: Option<String>,
    pub load_session: bool,
    pub mcp_capabilities: McpCapabilitiesSummary,
    pub prompt_capabilities: PromptCapabilitiesSummary,
    pub session_capabilities: SessionCapabilitiesSummary,
    pub auth_methods: Vec<AuthMethodSummary>,
    pub raw_meta_keys: Vec<String>,
    /// Takes a prompt into the running turn (`_session/steering`).
    pub steering: bool,
}

impl AgentCapabilitiesSummary {
    pub fn from_initialize(resp: &InitializeResponse) -> Self {
        let (agent_name, agent_title, agent_version) = match &resp.agent_info {
            Some(info) => (
                Some(info.name.clone()),
                info.title.clone(),
                Some(info.version.clone()),
            ),
            None => (None, None, None),
        };
        let raw_meta_keys = resp
            .meta
            .as_ref()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();

        Self {
            protocol_version: resp.protocol_version,
            agent_name,
            agent_title,
            agent_version,
            load_session: resp.agent_capabilities.load_session,
            mcp_capabilities: McpCapabilitiesSummary {
                http: resp.agent_capabilities.mcp_capabilities.http,
                sse: resp.agent_capabilities.mcp_capabilities.sse,
            },
            prompt_capabilities: PromptCapabilitiesSummary {
                image: resp.agent_capabilities.prompt_capabilities.image,
                audio: resp.agent_capabilities.prompt_capabilities.audio,
                embedded_context: resp.agent_capabilities.prompt_capabilities.embedded_context,
            },
            session_capabilities: SessionCapabilitiesSummary {
                list: resp.agent_capabilities.session_capabilities.list.is_some(),
                delete: resp
                    .agent_capabilities
                    .session_capabilities
                    .delete
                    .is_some(),
                resume: resp
                    .agent_capabilities
                    .session_capabilities
                    .resume
                    .is_some(),
                close: resp.agent_capabilities.session_capabilities.close.is_some(),
            },
            auth_methods: summarize_auth_methods(&resp.auth_methods),
            raw_meta_keys,
            steering: resp
                .meta
                .as_ref()
                .and_then(|meta| meta.get("steering")?.get("supported")?.as_bool())
                .unwrap_or(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpCapabilitiesSummary {
    pub http: bool,
    pub sse: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptCapabilitiesSummary {
    pub image: bool,
    pub audio: bool,
    pub embedded_context: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionCapabilitiesSummary {
    pub list: bool,
    pub delete: bool,
    pub resume: bool,
    pub close: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthMethodSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub kind: AuthKind,
    /// Additional arguments for [`AuthKind::TerminalInteractive`].
    pub args: Vec<String>,
    /// Additional environment overrides for [`AuthKind::TerminalInteractive`].
    pub env: BTreeMap<String, String>,
}

/// Generic MCP server descriptor mapped onto official ACP v1 `McpServer`.
#[derive(Debug, Clone)]
pub enum McpServerSpec {
    Http {
        name: String,
        url: String,
        headers: Vec<(String, RedactedSecret)>,
    },
    Sse {
        name: String,
        url: String,
        headers: Vec<(String, RedactedSecret)>,
    },
    Stdio {
        name: String,
        command: PathBuf,
        args: Vec<String>,
        env: Vec<(String, RedactedSecret)>,
    },
}

impl McpServerSpec {
    pub fn to_acp_mcp_server(&self) -> McpServer {
        match self {
            Self::Http { name, url, headers } => {
                let hdrs = headers
                    .iter()
                    .map(|(k, v)| HttpHeader::new(k.clone(), v.expose().to_string()))
                    .collect();
                McpServer::Http(McpServerHttp::new(name.clone(), url.clone()).headers(hdrs))
            }
            Self::Sse { name, url, headers } => {
                let hdrs = headers
                    .iter()
                    .map(|(k, v)| HttpHeader::new(k.clone(), v.expose().to_string()))
                    .collect();
                McpServer::Sse(McpServerSse::new(name.clone(), url.clone()).headers(hdrs))
            }
            Self::Stdio {
                name,
                command,
                args,
                env,
            } => {
                let envs = env
                    .iter()
                    .map(|(k, v)| {
                        agent_client_protocol::v1::schema::EnvVariable::new(
                            k.clone(),
                            v.expose().to_string(),
                        )
                    })
                    .collect();
                McpServer::Stdio(
                    McpServerStdio::new(name.clone(), command.clone())
                        .args(args.clone())
                        .env(envs),
                )
            }
        }
    }
}

/// One part of a user prompt sent over ACP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptPart {
    Text(String),
    Image {
        mime_type: String,
        data_base64: String,
    },
    File {
        path: PathBuf,
        mime_type: Option<String>,
    },
}

/// Convert a filesystem path to an RFC 8089 `file://` URI with proper
/// percent-encoding for spaces, non-ASCII UTF-8 bytes, and Windows drive/UNC paths.
pub fn path_to_file_uri(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = match raw.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => raw.as_ref(),
    };

    // Windows UNC path: \\server\share\...
    if let Some(unc) = stripped.strip_prefix(r"\\") {
        let mut parts = unc.split(['\\', '/']).filter(|s| !s.is_empty());
        let host = parts.next().unwrap_or_default();
        let mut out = format!("file://{host}");
        for seg in parts {
            out.push('/');
            percent_encode_segment(seg, &mut out);
        }
        return out;
    }

    // Windows drive path: C:\... or C:/...
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let rest = stripped[2..].trim_start_matches(['\\', '/']);
        let mut out = format!("file:///{drive}:");
        for seg in rest.split(['\\', '/']).filter(|s| !s.is_empty()) {
            out.push('/');
            percent_encode_segment(seg, &mut out);
        }
        if out.len() == "file:///C:".len() {
            out.push('/');
        }
        return out;
    }

    // POSIX absolute or relative path
    let mut out = String::from("file://");
    let normalized = stripped.replace('\\', "/");
    for seg in normalized.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        percent_encode_segment(seg, &mut out);
    }
    if out.len() == "file://".len() {
        out.push('/');
    }
    out
}

fn percent_encode_segment(seg: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in seg.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
}

/// Summary of the agent's advertised session modes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionModesSummary {
    pub current_mode_id: String,
    pub available_modes: Vec<SessionModeSummary>,
}

impl SessionModesSummary {
    pub fn from_acp(state: &SessionModeState) -> Self {
        Self {
            current_mode_id: state.current_mode_id.0.to_string(),
            available_modes: state
                .available_modes
                .iter()
                .map(|m| SessionModeSummary {
                    id: m.id.0.to_string(),
                    name: m.name.clone(),
                    description: m.description.clone(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionModeSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// Summary of a single dynamic ACP session configuration option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOptionSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// Semantic category string (`"mode"`, `"model"`, `"model_config"`,
    /// `"speed"`, `"thought_level"`, or custom).
    pub category: Option<String>,
    pub kind: ConfigOptionKindSummary,
}

impl ConfigOptionSummary {
    pub fn from_acp(opt: &SessionConfigOption) -> Self {
        let category = opt.category.as_ref().map(|c| match c {
            SessionConfigOptionCategory::Mode => "mode".to_string(),
            SessionConfigOptionCategory::Model => "model".to_string(),
            SessionConfigOptionCategory::ModelConfig => "model_config".to_string(),
            SessionConfigOptionCategory::Speed => "speed".to_string(),
            SessionConfigOptionCategory::ThoughtLevel => "thought_level".to_string(),
            SessionConfigOptionCategory::Other(other) => other.clone(),
            _ => "other".to_string(),
        });

        let kind = match &opt.kind {
            SessionConfigKind::Select(sel) => {
                let mut options = Vec::new();
                match &sel.options {
                    SessionConfigSelectOptions::Ungrouped(items) => {
                        for item in items {
                            options.push(ConfigChoiceSummary {
                                value: item.value.0.to_string(),
                                name: item.name.clone(),
                                description: item.description.clone(),
                                group: None,
                            });
                        }
                    }
                    SessionConfigSelectOptions::Grouped(groups) => {
                        for group in groups {
                            for item in &group.options {
                                options.push(ConfigChoiceSummary {
                                    value: item.value.0.to_string(),
                                    name: item.name.clone(),
                                    description: item.description.clone(),
                                    group: Some(group.name.clone()),
                                });
                            }
                        }
                    }
                    _ => {}
                }
                ConfigOptionKindSummary::Select {
                    current_value: sel.current_value.0.to_string(),
                    options,
                }
            }
            SessionConfigKind::Boolean(b) => ConfigOptionKindSummary::Boolean {
                current_value: b.current_value,
            },
            _ => ConfigOptionKindSummary::Unknown,
        };

        Self {
            id: opt.id.0.to_string(),
            name: opt.name.clone(),
            description: opt.description.clone(),
            category,
            kind,
        }
    }

    pub fn from_acp_slice(opts: &[SessionConfigOption]) -> Vec<Self> {
        opts.iter().map(Self::from_acp).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigOptionKindSummary {
    Select {
        current_value: String,
        options: Vec<ConfigChoiceSummary>,
    },
    Boolean {
        current_value: bool,
    },
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChoiceSummary {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
    pub group: Option<String>,
}

/// Value passed to `session/set_config_option`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionConfigValue {
    ValueId(String),
    Boolean(bool),
}

impl SessionConfigValue {
    pub fn to_acp(&self) -> SessionConfigOptionValue {
        match self {
            Self::ValueId(id) => SessionConfigOptionValue::value_id(id.clone()),
            Self::Boolean(b) => SessionConfigOptionValue::boolean(*b),
        }
    }
}

/// Convenience projection for dynamic model-selector config options advertised
/// by the agent (never hardcoded model IDs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOptionSummary {
    pub config_id: String,
    pub name: String,
    pub current_model_id: String,
    pub choices: Vec<ConfigChoiceSummary>,
}

/// Extract model-selector options from the agent's dynamic session config
/// options (matches `category == Some("model")`).
pub fn extract_model_options(config_options: &[ConfigOptionSummary]) -> Vec<ModelOptionSummary> {
    config_options
        .iter()
        .filter(|opt| opt.category.as_deref() == Some("model"))
        .filter_map(|opt| match &opt.kind {
            ConfigOptionKindSummary::Select {
                current_value,
                options,
            } => Some(ModelOptionSummary {
                config_id: opt.id.clone(),
                name: opt.name.clone(),
                current_model_id: current_value.clone(),
                choices: options.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// Summary of a permission option presented by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOptionSummary {
    pub option_id: String,
    pub name: String,
    pub kind: PermissionOptionKindSummary,
}

impl PermissionOptionSummary {
    pub fn from_acp(opt: &PermissionOption) -> Self {
        let kind = match opt.kind {
            PermissionOptionKind::AllowOnce => PermissionOptionKindSummary::AllowOnce,
            PermissionOptionKind::AllowAlways => PermissionOptionKindSummary::AllowAlways,
            PermissionOptionKind::RejectOnce => PermissionOptionKindSummary::RejectOnce,
            PermissionOptionKind::RejectAlways => PermissionOptionKindSummary::RejectAlways,
            _ => PermissionOptionKindSummary::Unknown,
        };
        Self {
            option_id: opt.option_id.0.to_string(),
            name: opt.name.clone(),
            kind,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionOptionKindSummary {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Unknown,
}

/// Decision returned by a host permission handler for an incoming
/// `session/request_permission` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Cancel/deny the permission request (safe default).
    Cancelled,
    /// Select a specific option ID provided by the agent.
    SelectOption(String),
}

/// Report returned when a session worker exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    pub exit_code: Option<i32>,
    pub stderr_tail: Option<String>,
    pub forced_kill: bool,
    pub error: Option<String>,
}

/// A conversation that the agent kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSession {
    pub id: String,
    pub title: Option<String>,
    /// When something was last said in it, as ISO 8601.
    pub updated_at: Option<String>,
}

/// A message of a conversation that was opened again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayedMessage {
    pub from_user: bool,
    pub text: String,
}

/// Normalized streaming event emitted by `AcpSessionHandle` and the
/// background session worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    Initialized {
        capabilities: AgentCapabilitiesSummary,
        auth_guidance: Vec<AuthGuidance>,
    },
    SessionReady {
        session_id: String,
        modes: Option<SessionModesSummary>,
        config_options: Vec<ConfigOptionSummary>,
        model_options: Vec<ModelOptionSummary>,
    },
    /// What was said in the conversation that was opened again. Follows `SessionReady`.
    Replayed(Vec<ReplayedMessage>),
    /// The conversation to open again is gone, so a new one was started. Follows `SessionReady`.
    RestoreFailed(String),
    /// The answer to `SessionCommand::ListSessions`.
    SessionsListed(Result<Vec<StoredSession>, String>),
    /// The answer to `SessionCommand::DeleteSession`.
    SessionDeleted {
        session_id: String,
        result: Result<(), String>,
    },
    AuthRequired {
        message: String,
        methods: Vec<AuthMethodSummary>,
    },
    MessageChunk(String),
    ThoughtChunk(String),
    ToolCall {
        tool_call_id: String,
        title: String,
        kind: String,
        status: String,
    },
    ToolCallUpdate {
        tool_call_id: String,
        title: Option<String>,
        status: Option<String>,
    },
    PlanUpdated,
    ModeUpdated {
        current_mode_id: String,
    },
    ConfigOptionsUpdated {
        config_options: Vec<ConfigOptionSummary>,
        model_options: Vec<ModelOptionSummary>,
    },
    /// The assistant accepted a change the host asked for: a config option, or with no
    /// `config_id` the session mode. The new state came just before. A refused change is a
    /// [`SessionEvent::ControlError`].
    SettingChanged {
        config_id: Option<String>,
        value: SessionConfigValue,
    },
    /// The answer to [`SessionCommand::Steer`](crate::worker::SessionCommand::Steer): whether the
    /// prompt joined the running turn. If not, it was not used.
    Steered {
        id: String,
        joined: bool,
    },
    /// How much of the assistant's context window is in use, when it says.
    Usage {
        used: u64,
        size: u64,
    },
    OtherUpdate,
    /// Emitted when the agent requests permission for a tool call.
    ///
    /// - When `decision` is `Some(PermissionDecision::Cancelled)`, the request
    ///   was already auto-denied (default-deny policy).
    /// - When `decision` is `None`, the worker is waiting non-blockingly for
    ///   `SessionCommand::RespondPermission { request_id, decision }`.
    PermissionRequested {
        request_id: u64,
        tool_call_id: String,
        tool_name: Option<String>,
        tool_kind: Option<String>,
        title: Option<String>,
        /// The files the call names, in its locations and its diffs.
        paths: Vec<PathBuf>,
        options: Vec<PermissionOptionSummary>,
        decision: Option<PermissionDecision>,
    },
    PermissionResolved {
        request_id: u64,
        tool_call_id: String,
        decision: PermissionDecision,
    },
    /// The assistant asks; reply with `SessionCommand::AnswerQuestion`.
    QuestionAsked {
        request_id: u64,
        question: Question,
    },
    /// The question got its one answer: the host's, or `Cancel` from a stop, the end of
    /// the session, or the assistant withdrawing it.
    QuestionClosed {
        request_id: u64,
        answer: QuestionAnswer,
    },
    /// A request that cannot be shown was answered with `invalid params`.
    QuestionRefused(QuestionRefusal),
    PromptComplete {
        stop_reason: StopReason,
    },
    PromptError {
        code: i32,
        message: String,
    },
    ControlError {
        operation: String,
        code: Option<i32>,
        message: String,
    },
    Closed(ShutdownReport),
}
