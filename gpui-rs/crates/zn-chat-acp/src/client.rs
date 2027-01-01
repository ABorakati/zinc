use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::util::MatchDispatch;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, CancelNotification, CloseSessionRequest, ContentBlock, ContentChunk,
    ImageContent, Implementation, InitializeRequest, NewSessionRequest, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, ResourceLink, SelectedPermissionOutcome,
    SessionId, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionModeRequest, DeleteSessionRequest, ListSessionsRequest, LoadSessionRequest,
    SessionConfigOption, SessionModeState, StopReason, ToolCallContent, ToolCallUpdate, ToolCallUpdateFields,
};
use agent_client_protocol::v1::{ActiveSession, ConnectionTo, SessionMessage, SessionSetup};
use agent_client_protocol::{Agent, ByteStreams, Client, UntypedMessage,
};
use futures::FutureExt as _;
use futures::io::{AsyncRead, AsyncWrite};
use serde_json::Map;

use crate::error::{AcpError, AcpResult, error_message};
use crate::policy::{
    AuthGuidance, McpCompatibility, assess_mcp_compatibility, build_auth_guidance,
};
use crate::types::{
    AgentCapabilitiesSummary, ClientConfig, ConfigOptionSummary, McpEnforcement, McpServerSpec,
    ModelOptionSummary, PermissionDecision, PermissionOptionSummary, PromptPart, ReplayedMessage,
    StoredSession,
    SessionConfigValue, SessionEvent, SessionModesSummary, extract_model_options, path_to_file_uri,
};

/// Callback invoked when the agent sends `session/request_permission`.
/// Implementations represent the host authority; the default always returns
/// [`PermissionDecision::Cancelled`] (default-deny).
pub type PermissionHandler =
    Arc<dyn Fn(&RequestPermissionRequest) -> PermissionDecision + Send + Sync>;

/// Cloneable cancellation handle allowing any caller task to issue an official
/// ACP `session/cancel` notification concurrently while a prompt turn is
/// streaming.
#[derive(Clone, Debug)]
pub struct AcpCancelHandle {
    connection: ConnectionTo<Agent>,
    session_id: SessionId,
}

impl AcpCancelHandle {
    /// Send `session/cancel` to the agent for this session.
    pub fn cancel(&self) -> AcpResult<()> {
        self.connection
            .send_notification_to(Agent, CancelNotification::new(self.session_id.clone()))
            .map_err(AcpError::from)
    }

    /// The ACP session ID targeted by this cancel handle.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }
}

/// High-level ACP v1 client bound to a single connection over async byte
/// streams.
pub struct AcpClient {
    connection: ConnectionTo<Agent>,
    config: ClientConfig,
    capabilities: AgentCapabilitiesSummary,
}

impl AcpClient {
    /// Negotiate `initialize` over the provided connection using explicit
    /// `ClientCapabilities` (fs/terminal denied by default).
    pub(crate) async fn init_on(
        connection: ConnectionTo<Agent>,
        config: ClientConfig,
    ) -> AcpResult<Self> {
        Self::init_on_with_auth_terminal(connection, config, false).await
    }

    pub(crate) async fn init_on_with_auth_terminal(
        connection: ConnectionTo<Agent>,
        config: ClientConfig,
        allow_auth_terminal: bool,
    ) -> AcpResult<Self> {
        let req = InitializeRequest::new(ProtocolVersion::V1)
            .client_capabilities(config.to_client_capabilities_with_auth_terminal(allow_auth_terminal))
            .client_info(Implementation::new(
                config.name.clone(),
                config.version.clone(),
            ));

        let resp = connection
            .send_request(req)
            .block_task()
            .await
            .map_err(AcpError::from)?;

        if resp.protocol_version != ProtocolVersion::V1 {
            return Err(AcpError::UnsupportedProtocolVersion {
                negotiated: format!("{:?}", resp.protocol_version),
                expected: "V1".to_string(),
            });
        }

        let capabilities = AgentCapabilitiesSummary::from_initialize(&resp);
        Ok(Self {
            connection,
            config,
            capabilities,
        })
    }

    /// Access the negotiated agent capabilities summary.
    pub fn capabilities(&self) -> &AgentCapabilitiesSummary {
        &self.capabilities
    }

    /// Build plain-language login guidance for the agent's advertised auth
    /// methods without handling or inspecting credentials.
    pub fn auth_guidance(&self) -> Vec<AuthGuidance> {
        build_auth_guidance(&self.capabilities.auth_methods)
    }

    /// Assess requested MCP servers against the agent's advertised capabilities.
    pub fn check_mcp_compatibility(&self, servers: &[McpServerSpec]) -> McpCompatibility {
        assess_mcp_compatibility(&self.capabilities, servers)
    }

    /// Send an official ACP `authenticate` request using an advertised method ID.
    /// Zinc does not store or proxy credentials; callers should only pass
    /// optional opaque metadata required by the official protocol flow.
    pub async fn authenticate(
        &self,
        method_id: impl Into<String>,
        meta: Option<Map<String, serde_json::Value>>,
    ) -> AcpResult<()> {
        let mut req = AuthenticateRequest::new(method_id.into());
        if let Some(m) = meta {
            req = req.meta(m);
        }
        self.connection
            .send_request(req)
            .block_task()
            .await
            .map_err(AcpError::from)?;
        Ok(())
    }

    /// Start a new ACP session (`session/new`) after validating MCP transport
    /// compatibility according to [`ClientConfig::mcp_enforcement`].
    pub async fn start_session(
        &self,
        cwd: impl AsRef<Path>,
        mcp_servers: &[McpServerSpec],
    ) -> AcpResult<AcpSessionHandle> {
        self.require_mcp(mcp_servers)?;
        let req = NewSessionRequest::new(cwd.as_ref())
            .mcp_servers(mcp_servers.iter().map(McpServerSpec::to_acp_mcp_server).collect())
            .meta(self.config.session_meta.clone());
        let SessionSetup {
            session, response, ..
        } = self
            .connection
            .build_session_from(req)
            .block_task()
            .start_session()
            .await
            .map_err(|err| self.session_error(err))?;
        Ok(AcpSessionHandle::new(session, response.modes, response.config_options))
    }

    /// Opens a conversation the agent kept (`session/load`). The agent first repeats what was
    /// said, which [`AcpSessionHandle::take_replay`] returns. Only call when
    /// `capabilities.load_session` is `true`.
    pub async fn load_session(
        &self,
        session_id: &str,
        cwd: impl AsRef<Path>,
        mcp_servers: &[McpServerSpec],
    ) -> AcpResult<AcpSessionHandle> {
        self.require_mcp(mcp_servers)?;
        let req = LoadSessionRequest::new(SessionId::new(session_id.to_owned()), cwd.as_ref())
            .mcp_servers(mcp_servers.iter().map(McpServerSpec::to_acp_mcp_server).collect())
            .meta(self.config.session_meta.clone());
        let SessionSetup {
            session, response, ..
        } = self
            .connection
            .load_session_from(req)
            .block_task()
            .start_session()
            .await
            .map_err(|err| self.session_error(err))?;
        Ok(AcpSessionHandle::new(session, response.modes, response.config_options))
    }

    /// Conversations the agent kept for `cwd`, the latest first, without those of other folders:
    /// an agent may ignore the filter.
    pub async fn list_sessions(
        connection: ConnectionTo<Agent>,
        cwd: PathBuf,
    ) -> AcpResult<Vec<StoredSession>> {
        // An agent may filter after it cut the pages, so that many of them are empty.
        const MAX_PAGES: usize = 40;
        const MAX_SESSIONS: usize = 500;
        let same = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let wanted = same(&cwd);
        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut req = ListSessionsRequest::new().cwd(cwd.clone());
            if let Some(cursor) = cursor.take() {
                req = req.cursor(cursor);
            }
            let page = connection.send_request(req).block_task().await.map_err(AcpError::from)?;
            found.extend(page.sessions.into_iter().filter(|s| same(&s.cwd) == wanted).map(|s| {
                StoredSession {
                    id: s.session_id.0.to_string(),
                    title: s.title.filter(|title| !title.trim().is_empty()),
                    updated_at: s.updated_at,
                }
            }));
            cursor = page.next_cursor;
            if cursor.is_none() || found.len() >= MAX_SESSIONS {
                break;
            }
        }
        Ok(found)
    }

    /// Deletes a conversation the agent kept. Only call when
    /// `capabilities.session_capabilities.delete` is `true`.
    pub async fn delete_session(connection: ConnectionTo<Agent>, session_id: String) -> AcpResult<()> {
        let req = DeleteSessionRequest::new(SessionId::new(session_id));
        connection.send_request(req).block_task().await.map_err(AcpError::from)?;
        Ok(())
    }

    fn session_error(&self, err: agent_client_protocol::Error) -> AcpError {
        match AcpError::from(err) {
            AcpError::AuthRequired { message, .. } => AcpError::AuthRequired {
                method_count: self.capabilities.auth_methods.len(),
                message,
            },
            other => other,
        }
    }

    fn require_mcp(&self, mcp_servers: &[McpServerSpec]) -> AcpResult<()> {
        let compat = self.check_mcp_compatibility(mcp_servers);
        if self.config.mcp_enforcement == McpEnforcement::Strict && !compat.is_fully_supported() {
            let details = compat
                .unsupported
                .iter()
                .map(|u| format!("{} ({}): {}", u.name, u.transport, u.reason))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(AcpError::UnsupportedMcpTransport { details });
        }
        Ok(())
    }

    /// Access the raw SDK v1 connection handle for advanced protocol requests.
    pub fn connection(&self) -> &ConnectionTo<Agent> {
        &self.connection
    }
}

/// Active ACP v1 session wrapper exposing streaming updates, dynamic config /
/// model options, concurrent cancellation, and default-deny permission
/// handling.
pub struct AcpSessionHandle {
    pub(crate) inner: ActiveSession<'static, Agent>,
    permission_handler: PermissionHandler,
    modes: Option<SessionModesSummary>,
    config_options: Vec<ConfigOptionSummary>,
    model_options: Vec<ModelOptionSummary>,
    next_permission_id: u64,
}

impl AcpSessionHandle {
    fn new(
        inner: ActiveSession<'static, Agent>,
        modes: Option<SessionModeState>,
        config_options: Option<Vec<SessionConfigOption>>,
    ) -> Self {
        let config_options =
            config_options.as_deref().map(ConfigOptionSummary::from_acp_slice).unwrap_or_default();
        Self {
            inner,
            permission_handler: default_deny_permission_handler(),
            modes: modes.as_ref().map(SessionModesSummary::from_acp),
            model_options: extract_model_options(&config_options),
            config_options,
            next_permission_id: 1,
        }
    }

    /// What a loaded session repeated of its conversation, and its other news. The agent sends all
    /// of it before it answers `session/load`, so it is here already.
    pub(crate) async fn take_replay(&mut self) -> AcpResult<(Vec<ReplayedMessage>, Vec<SessionEvent>)> {
        let mut replay = Replay::default();
        let mut news = Vec::new();
        while let Some(message) = self.inner.read_update().now_or_never() {
            let SessionMessage::Message(dispatch) = message.map_err(AcpError::from)? else {
                continue;
            };
            MatchDispatch::new(dispatch.into_raw())
                .if_notification(async |notif: SessionNotification| {
                    if let Some(event) = replay.take(notif.update) {
                        self.apply_event_state(&event);
                        news.push(event);
                    }
                    Ok(())
                })
                .await
                .otherwise_ignore()
                .map_err(AcpError::from)?;
        }
        Ok((replay.messages, news))
    }

    /// Install a custom host permission handler for
    /// `session/request_permission` requests.
    pub fn set_permission_handler(&mut self, handler: PermissionHandler) {
        self.permission_handler = handler;
    }

    /// Return the ACP session ID.
    pub fn session_id(&self) -> &SessionId {
        self.inner.session_id()
    }

    /// Return the latest advertised session modes, if any.
    pub fn modes(&self) -> Option<&SessionModesSummary> {
        self.modes.as_ref()
    }

    /// Return the latest dynamic session configuration options.
    pub fn config_options(&self) -> &[ConfigOptionSummary] {
        &self.config_options
    }

    /// Return the latest dynamic model-selector options extracted from
    /// `config_options`.
    pub fn model_options(&self) -> &[ModelOptionSummary] {
        &self.model_options
    }

    /// Return a cloneable handle that can issue `session/cancel` concurrently
    /// while a prompt turn is streaming.
    pub fn cancel_handle(&self) -> AcpCancelHandle {
        AcpCancelHandle {
            connection: self.inner.connection().clone(),
            session_id: self.inner.session_id().clone(),
        }
    }

    /// Send a plain-text prompt turn (`session/prompt`).
    pub fn send_prompt(&mut self, text: impl ToString) -> AcpResult<()> {
        self.inner.send_prompt(text).map_err(AcpError::from)
    }

    /// Send a multi-part prompt (`text`, `image`, `resource_link`) respecting
    /// the agent's advertised `promptCapabilities.image`.
    pub fn send_prompt_parts(
        &mut self,
        parts: &[PromptPart],
        supports_image: bool,
    ) -> AcpResult<()> {
        let blocks = prompt_parts_to_blocks(parts, supports_image);
        if blocks.is_empty() {
            return Err(AcpError::InvalidConfig(
                "prompt contains no sendable content blocks".to_string(),
            ));
        }
        self.inner.send_prompt_blocks(blocks).map_err(AcpError::from)
    }

    /// The request that puts a prompt into the running turn. An assistant without a running turn
    /// gives the prompt back instead of starting one.
    pub(crate) fn steering_request(
        &self,
        parts: &[PromptPart],
        supports_image: bool,
    ) -> AcpResult<UntypedMessage> {
        UntypedMessage::new(
            "_session/steering",
            serde_json::json!({
                "sessionId": self.inner.session_id(),
                "prompt": prompt_parts_to_blocks(parts, supports_image),
                "_meta": { "steering": { "idleBehavior": "promptRequired" } },
            }),
        )
        .map_err(AcpError::from)
    }

    /// Cancel the current prompt turn (`session/cancel`).
    pub fn cancel(&self) -> AcpResult<()> {
        self.cancel_handle().cancel()
    }

    /// Set a dynamic session configuration option (such as model selection) and
    /// return the updated option list reported by the agent.
    pub async fn set_config_option(
        &mut self,
        config_id: impl Into<String>,
        value: SessionConfigValue,
    ) -> AcpResult<Vec<ConfigOptionSummary>> {
        let req = SetSessionConfigOptionRequest::new(
            self.inner.session_id().clone(),
            config_id.into(),
            value.to_acp(),
        );
        let resp = self
            .inner
            .connection()
            .send_request(req)
            .block_task()
            .await
            .map_err(AcpError::from)?;
        let updated = ConfigOptionSummary::from_acp_slice(&resp.config_options);
        self.model_options = extract_model_options(&updated);
        self.config_options = updated.clone();
        Ok(updated)
    }

    /// Switch the session's active mode (`session/set_mode`).
    pub async fn set_mode(&mut self, mode_id: impl Into<String>) -> AcpResult<()> {
        let mode_id_str = mode_id.into();
        let req = SetSessionModeRequest::new(self.inner.session_id().clone(), mode_id_str.clone());
        self.inner
            .connection()
            .send_request(req)
            .block_task()
            .await
            .map_err(AcpError::from)?;
        if let Some(modes) = self.modes.as_mut() {
            modes.current_mode_id = mode_id_str;
        }
        Ok(())
    }

    /// Ask the agent to close this session (`session/close`). Only call when
    /// `capabilities.session_capabilities.close` is `true`.
    pub async fn close(&self) -> AcpResult<()> {
        let req = CloseSessionRequest::new(self.inner.session_id().clone());
        self.inner
            .connection()
            .send_request(req)
            .block_task()
            .await
            .map_err(AcpError::from)?;
        Ok(())
    }

    /// Read and normalize the next event on the session stream.
    pub async fn next_event(&mut self) -> AcpResult<SessionEvent> {
        let msg = self.inner.read_update().await.map_err(AcpError::from)?;
        match msg {
            SessionMessage::Message(dispatch) => {
                let mut event: Option<SessionEvent> = None;
                let perm_handler = self.permission_handler.clone();
                let next_id = &mut self.next_permission_id;

                MatchDispatch::new(dispatch.into_raw())
                    .if_notification(async |notif: SessionNotification| {
                        event = Some(map_session_update(notif.update));
                        Ok(())
                    })
                    .await
                    .if_request(async |req: RequestPermissionRequest, responder| {
                        let request_id = *next_id;
                        *next_id = next_id.saturating_add(1);

                        let options = req
                            .options
                            .iter()
                            .map(PermissionOptionSummary::from_acp)
                            .collect::<Vec<_>>();
                        let raw_decision = perm_handler(&req);
                        let (outcome, effective_decision) =
                            resolve_permission_decision(&options, &raw_decision);
                        let tool_call_id = req.tool_call.tool_call_id.0.to_string();
                        let (tool_name, tool_kind) = tool_identity(&req.tool_call);
                        let title = req.tool_call.fields.title.clone();
                        let paths = named_paths(&req.tool_call.fields);
                        responder.respond(RequestPermissionResponse::new(outcome))?;
                        event = Some(SessionEvent::PermissionRequested {
                            request_id,
                            tool_call_id,
                            tool_name,
                            tool_kind,
                            title,
                            paths,
                            options,
                            decision: Some(effective_decision),
                        });
                        Ok(())
                    })
                    .await
                    .otherwise_ignore()
                    .map_err(AcpError::from)?;

                if let Some(ev) = &event {
                    self.apply_event_state(ev);
                }
                Ok(event.unwrap_or(SessionEvent::OtherUpdate))
            }
            SessionMessage::PromptResponse(res) => match res {
                Ok(resp) => Ok(SessionEvent::PromptComplete {
                    stop_reason: resp.stop_reason,
                }),
                Err(err) => Ok(SessionEvent::PromptError {
                    code: i32::from(err.code),
                    message: error_message(err),
                }),
            },
            _ => Ok(SessionEvent::OtherUpdate),
        }
    }

    pub(crate) fn apply_event_state(&mut self, ev: &SessionEvent) {
        match ev {
            SessionEvent::ModeUpdated { current_mode_id } => {
                if let Some(modes) = self.modes.as_mut() {
                    modes.current_mode_id = current_mode_id.clone();
                }
            }
            SessionEvent::ConfigOptionsUpdated {
                config_options,
                model_options,
            } => {
                self.config_options = config_options.clone();
                self.model_options = model_options.clone();
            }
            _ => {}
        }
    }

    /// Drive a prompt turn to completion, invoking `on_event` for each event
    /// and returning the terminal [`StopReason`].
    pub async fn run_prompt_turn(
        &mut self,
        text: impl ToString,
        mut on_event: impl FnMut(SessionEvent),
    ) -> AcpResult<StopReason> {
        self.send_prompt(text)?;
        loop {
            let ev = self.next_event().await?;
            match &ev {
                SessionEvent::PromptComplete { stop_reason } => {
                    let sr = *stop_reason;
                    on_event(ev);
                    return Ok(sr);
                }
                SessionEvent::PromptError { code, message } => {
                    let err = AcpError::Protocol {
                        code: *code,
                        message: message.clone(),
                    };
                    on_event(ev);
                    return Err(err);
                }
                _ => on_event(ev),
            }
        }
    }
}

/// Connect the official `agent-client-protocol` v1 client over async
/// `futures::io` byte streams (NO SDK launcher), negotiate `initialize`, and
/// execute `op`.
pub async fn connect_with_byte_streams<R, W, T>(
    reader: R,
    writer: W,
    config: ClientConfig,
    op: impl AsyncFnOnce(&AcpClient) -> AcpResult<T>,
) -> AcpResult<T>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
    T: Send + 'static,
{
    let transport = ByteStreams::new(writer, reader);
    let client_name = config.name.clone();
    let mut inner_err: Option<AcpError> = None;

    let res = Client
        .v1()
        .name(client_name)
        .connect_with(transport, async |cx| {
            let client = match AcpClient::init_on(cx, config).await {
                Ok(c) => c,
                Err(e) => {
                    inner_err = Some(e);
                    return Err(agent_client_protocol::Error::internal_error());
                }
            };
            match op(&client).await {
                Ok(val) => Ok(val),
                Err(e) => {
                    inner_err = Some(e);
                    Err(agent_client_protocol::Error::internal_error())
                }
            }
        })
        .await;

    match res {
        Ok(val) => Ok(val),
        Err(sdk_err) => {
            if let Some(err) = inner_err {
                Err(err)
            } else {
                Err(AcpError::from(sdk_err))
            }
        }
    }
}

/// The tool's real name and kind.
///
/// Some agents run every MCP tool through one built-in tool called `call_mcp_tool` and name
/// the server and the tool in its input. That input is what the agent acts on, so it says
/// which tool will run, and the wrapper's own kind says nothing. The result is the common
/// `mcp__server__tool` form.
///
/// Oh My Pi runs MCP tools as commands and asks about them without a name: the call's id then
/// starts with `omp-side:`, which no model can choose, and its title is `server/tool`.
pub(crate) fn tool_identity(call: &ToolCallUpdate) -> (Option<String>, Option<String>) {
    let fields = &call.fields;
    if fields.name.is_none()
        && call.tool_call_id.0.starts_with("omp-side:")
        && let Some((server, tool)) = fields.title.as_deref().and_then(|t| t.split_once('/'))
    {
        return (Some(format!("mcp__{server}__{tool}")), None);
    }
    if fields.name.as_deref() == Some("call_mcp_tool")
        && let Some(input) = &fields.raw_input
        && let Some(server) = input.get("ServerName").and_then(|v| v.as_str())
        && let Some(tool) = input.get("ToolName").and_then(|v| v.as_str())
    {
        return (Some(format!("mcp__{server}__{tool}")), None);
    }
    (fields.name.clone(), fields.kind.map(|k| format!("{k:?}")))
}

/// Every file a tool call names, in its locations and its diffs.
pub(crate) fn named_paths(fields: &ToolCallUpdateFields) -> Vec<PathBuf> {
    let located = fields.locations.iter().flatten().map(|l| l.path.clone());
    let diffs = fields.content.iter().flatten().filter_map(|c| match c {
        ToolCallContent::Diff(diff) => Some(diff.path.clone()),
        _ => None,
    });
    located.chain(diffs).collect()
}

pub(crate) fn default_deny_permission_handler() -> PermissionHandler {
    Arc::new(|_| PermissionDecision::Cancelled)
}

/// Enforce fail-closed permission validation: only an option ID explicitly
/// offered by the agent may be granted; anything else resolves to `Cancelled`.
pub(crate) fn resolve_permission_decision(
    offered: &[PermissionOptionSummary],
    decision: &PermissionDecision,
) -> (RequestPermissionOutcome, PermissionDecision) {
    match decision {
        PermissionDecision::Cancelled => (
            RequestPermissionOutcome::Cancelled,
            PermissionDecision::Cancelled,
        ),
        PermissionDecision::SelectOption(id) => {
            if offered.iter().any(|opt| &opt.option_id == id) {
                (
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id.clone())),
                    PermissionDecision::SelectOption(id.clone()),
                )
            } else {
                (
                    RequestPermissionOutcome::Cancelled,
                    PermissionDecision::Cancelled,
                )
            }
        }
    }
}

pub(crate) fn prompt_parts_to_blocks(
    parts: &[PromptPart],
    supports_image: bool,
) -> Vec<ContentBlock> {
    let mut blocks = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            PromptPart::Text(text) => blocks.push(text.clone().into()),
            PromptPart::Image {
                mime_type,
                data_base64,
            } => {
                if supports_image {
                    blocks.push(ContentBlock::Image(ImageContent::new(
                        data_base64.clone(),
                        mime_type.clone(),
                    )));
                }
            }
            PromptPart::File { path, mime_type } => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string_lossy().into_owned());
                let uri = path_to_file_uri(path);
                let mut link = ResourceLink::new(name, uri);
                if let Some(mt) = mime_type.clone() {
                    link = link.mime_type(mt);
                }
                if let Ok(meta) = std::fs::metadata(path)
                    && let Ok(size) = i64::try_from(meta.len())
                {
                    link = link.size(size);
                }
                blocks.push(ContentBlock::ResourceLink(link));
            }
        }
    }
    blocks
}

/// Puts the pieces of a repeated conversation together.
#[derive(Default)]
struct Replay {
    messages: Vec<ReplayedMessage>,
    message_id: Option<String>,
    /// Something else came in between, so the next piece starts a new paragraph.
    interrupted: bool,
}

impl Replay {
    /// Gives back what is not part of the conversation.
    fn take(&mut self, update: SessionUpdate) -> Option<SessionEvent> {
        let (from_user, chunk) = match update {
            SessionUpdate::UserMessageChunk(chunk) => (true, chunk),
            SessionUpdate::AgentMessageChunk(chunk) => (false, chunk),
            SessionUpdate::AgentThoughtChunk(_)
            | SessionUpdate::ToolCall(_)
            | SessionUpdate::ToolCallUpdate(_)
            | SessionUpdate::Plan(_) => {
                self.interrupted = true;
                return None;
            }
            other => return Some(map_session_update(other)),
        };
        let ContentBlock::Text(text) = chunk.content else {
            return None;
        };
        let id = chunk.message_id.map(|id| id.0.to_string());
        let other_message = id != self.message_id;
        self.message_id = id;
        match self.messages.last_mut() {
            // Two questions in a row are two messages; the parts of an answer are one.
            Some(last) if last.from_user == from_user && !(from_user && other_message) => {
                if (self.interrupted || other_message) && !last.text.is_empty() {
                    last.text.push_str("\n\n");
                }
                last.text.push_str(&text.text);
            }
            _ => self.messages.push(ReplayedMessage { from_user, text: text.text }),
        }
        self.interrupted = false;
        None
    }
}

pub(crate) fn map_session_update(update: SessionUpdate) -> SessionEvent {
    match update {
        SessionUpdate::AgentMessageChunk(ContentChunk {
            content: ContentBlock::Text(t),
            ..
        }) => SessionEvent::MessageChunk(t.text),
        SessionUpdate::AgentThoughtChunk(ContentChunk {
            content: ContentBlock::Text(t),
            ..
        }) => SessionEvent::ThoughtChunk(t.text),
        SessionUpdate::ToolCall(tc) => SessionEvent::ToolCall {
            tool_call_id: tc.tool_call_id.0.to_string(),
            title: tc.title,
            kind: format!("{:?}", tc.kind),
            status: format!("{:?}", tc.status),
        },
        SessionUpdate::ToolCallUpdate(tu) => SessionEvent::ToolCallUpdate {
            tool_call_id: tu.tool_call_id.0.to_string(),
            title: tu.fields.title,
            status: tu.fields.status.map(|s| format!("{s:?}")),
        },
        SessionUpdate::Plan(_) => SessionEvent::PlanUpdated,
        SessionUpdate::UsageUpdate(usage) => SessionEvent::Usage {
            used: usage.used,
            size: usage.size,
        },
        SessionUpdate::CurrentModeUpdate(m) => SessionEvent::ModeUpdated {
            current_mode_id: m.current_mode_id.0.to_string(),
        },
        SessionUpdate::ConfigOptionUpdate(update) => {
            let config_options = ConfigOptionSummary::from_acp_slice(&update.config_options);
            let model_options = extract_model_options(&config_options);
            SessionEvent::ConfigOptionsUpdated {
                config_options,
                model_options,
            }
        }
        _ => SessionEvent::OtherUpdate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(name: &str, input: serde_json::Value) -> (Option<String>, Option<String>) {
        let request: RequestPermissionRequest = serde_json::from_value(serde_json::json!({
            "sessionId": "s",
            "toolCall": {
                "toolCallId": "call_1",
                "name": name,
                "kind": "execute",
                "title": "MCP Tool search_passages",
                "rawInput": input
            },
            "options": []
        }))
        .expect("permission request");
        tool_identity(&request.tool_call)
    }

    #[test]
    fn a_side_call_of_oh_my_pi_is_named_after_its_title() {
        let named = |id: &str, title: &str| {
            let request: RequestPermissionRequest = serde_json::from_value(serde_json::json!({
                "sessionId": "s",
                "toolCall": { "toolCallId": id, "kind": "other", "title": title },
                "options": []
            }))
            .expect("permission request");
            tool_identity(&request.tool_call).0
        };
        let tool = "zinc-chat-broker/search_passages";
        assert_eq!(
            named("omp-side:1", tool),
            Some("mcp__zinc-chat-broker__search_passages".to_owned())
        );
        // A call of the model's own may carry any title.
        assert_eq!(named("toolu_1", tool), None);
        assert_eq!(named("omp-side:1", "web_search"), None);
    }

    #[test]
    fn only_the_mcp_wrapper_is_named_after_its_input() {
        let input = serde_json::json!({
            "ServerName": "zinc-chat-broker",
            "ToolName": "search_passages",
            "Arguments": { "query": "a" }
        });
        assert_eq!(
            identity("call_mcp_tool", input.clone()),
            (
                Some("mcp__zinc-chat-broker__search_passages".to_owned()),
                None
            )
        );
        // The same input on any other tool is just data the model chose.
        assert_eq!(
            identity("run_command", input),
            (Some("run_command".to_owned()), Some("Execute".to_owned()))
        );
        assert_eq!(
            identity("call_mcp_tool", serde_json::json!({ "ToolName": "x" })).0,
            Some("call_mcp_tool".to_owned())
        );
    }
}
