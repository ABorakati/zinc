use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use agent_client_protocol::util::MatchDispatch;
use agent_client_protocol::v1::SessionMessage;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, CloseSessionRequest, RequestPermissionRequest, RequestPermissionResponse,
    SessionNotification, SetSessionConfigOptionRequest, SetSessionModeRequest, StopReason,
};
use agent_client_protocol::{
    ByteStreams, Client, Dispatch, Handled, Responder, UntypedMessage, on_receive_dispatch,
};
use futures::Stream;
use futures::channel::{mpsc, oneshot};
use futures::executor::block_on;
use futures::future::{BoxFuture, FutureExt as _};
use futures::io::{AsyncRead, AsyncWrite};
use futures::stream::{FuturesUnordered, StreamExt as _};

use crate::client::{
    AcpClient, AcpSessionHandle, map_session_update, named_paths, resolve_permission_decision, tool_identity,
};
use crate::error::{AcpError, AcpResult, error_message};
use crate::policy::{AuthKind, PermissionPolicy, build_auth_guidance, filter_auth_methods};
use crate::question::{QuestionAnswer, parse_question};
use crate::runner::{AcpCommandSpec, AcpProcess};
use crate::types::{
    AuthMethodSummary, ClientConfig, ConfigOptionSummary, McpServerSpec, PermissionDecision,
    PermissionOptionSummary, PromptPart, SessionConfigValue, SessionEvent, ShutdownReport,
    extract_model_options,
};

/// Maximum time Zinc waits for an interactive sign-in flow before giving up.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(600);

/// Configuration required to spawn a background ACP session worker bound to an
/// installed agent command.
#[derive(Debug, Clone)]
pub struct SessionLaunchConfig {
    pub command: AcpCommandSpec,
    pub client: ClientConfig,
    pub mcp_servers: Vec<McpServerSpec>,
    /// A conversation the agent kept, to go on with instead of starting a new one.
    pub restore: Option<String>,
}

/// Non-blocking commands sent from the UI/host to the background session
/// worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCommand {
    /// Start sign-in using an advertised auth method ID (`authenticate` or terminal login).
    Authenticate { method_id: String },
    /// Start a prompt turn (`session/prompt`).
    Prompt(String),
    /// Start a multi-part prompt turn (`text`, `image`, `resource_link`).
    PromptParts(Vec<PromptPart>),
    /// Put a prompt into the running turn, for an assistant that can
    /// ([`AgentCapabilitiesSummary::steering`](crate::types::AgentCapabilitiesSummary::steering)).
    /// Answered by [`SessionEvent::Steered`] with the same `id`.
    Steer { id: String, parts: Vec<PromptPart> },
    /// Immediately send `session/cancel` and cancel any pending permissions.
    Cancel,
    /// Set a dynamic session configuration option (including model selection).
    SetConfigOption {
        config_id: String,
        value: SessionConfigValue,
    },
    /// Switch session mode (`session/set_mode`).
    SetMode { mode_id: String },
    /// Reply to a pending `SessionEvent::PermissionRequested` emitted while
    /// `PermissionPolicy::AskHost` is active.
    RespondPermission {
        request_id: u64,
        decision: PermissionDecision,
    },
    /// Reply to a pending `SessionEvent::QuestionAsked`.
    AnswerQuestion {
        request_id: u64,
        answer: QuestionAnswer,
    },
    /// Ask for the conversations the agent kept in this folder.
    ListSessions,
    /// Delete one of them.
    DeleteSession { session_id: String },
    /// Gracefully cancel, close session if supported, and terminate the worker.
    Shutdown,
}

/// Receiving end for normalized streaming [`SessionEvent`]s emitted by the
/// background worker. Usable from both non-blocking UI polling (`try_recv`) and
/// async executors (`Stream` / `next_event().await`).
pub struct SessionEventReceiver {
    rx: mpsc::UnboundedReceiver<SessionEvent>,
}

impl SessionEventReceiver {
    /// Non-blocking poll for the next event.
    pub fn try_recv(&mut self) -> Option<SessionEvent> {
        self.rx.try_recv().ok()
    }

    /// Await the next event on any async executor.
    pub async fn next_event(&mut self) -> Option<SessionEvent> {
        self.rx.next().await
    }
}

impl Stream for SessionEventReceiver {
    type Item = SessionEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.rx).poll_next(cx)
    }
}

/// Non-blocking handle held by the UI or caller to drive an active background
/// ACP session worker.
pub struct SessionWorkerHandle {
    cmd_tx: mpsc::UnboundedSender<SessionCommand>,
    events: Option<SessionEventReceiver>,
    join_handle: Option<JoinHandle<ShutdownReport>>,
    /// Ends a start that the agent does not answer, when commands are not read yet.
    stop_tx: mpsc::UnboundedSender<()>,
}

impl SessionWorkerHandle {
    /// Send a raw command without blocking the calling thread.
    pub fn send(&self, cmd: SessionCommand) -> AcpResult<()> {
        self.cmd_tx
            .unbounded_send(cmd)
            .map_err(|_| AcpError::WorkerClosed)
    }

    /// Start sign-in using an advertised method ID without blocking.
    pub fn authenticate(&self, method_id: impl Into<String>) -> AcpResult<()> {
        self.send(SessionCommand::Authenticate {
            method_id: method_id.into(),
        })
    }

    /// Queue a plain-text prompt turn without blocking.
    pub fn prompt(&self, text: impl Into<String>) -> AcpResult<()> {
        self.prompt_parts(vec![PromptPart::Text(text.into())])
    }

    /// Queue a multi-part prompt turn (text, images, and file links) without blocking.
    pub fn prompt_parts(&self, parts: Vec<PromptPart>) -> AcpResult<()> {
        self.send(SessionCommand::PromptParts(parts))
    }

    /// Put a prompt into the running turn without blocking.
    pub fn steer(&self, id: impl Into<String>, parts: Vec<PromptPart>) -> AcpResult<()> {
        self.send(SessionCommand::Steer { id: id.into(), parts })
    }

    /// Request immediate cancellation of the active turn and any pending
    /// permission requests without blocking.
    pub fn cancel(&self) -> AcpResult<()> {
        self.send(SessionCommand::Cancel)
    }

    /// Request updating a dynamic session configuration option (including model
    /// selection) without blocking.
    pub fn set_config_option(
        &self,
        config_id: impl Into<String>,
        value: SessionConfigValue,
    ) -> AcpResult<()> {
        self.send(SessionCommand::SetConfigOption {
            config_id: config_id.into(),
            value,
        })
    }

    /// Request switching the session mode without blocking.
    pub fn set_mode(&self, mode_id: impl Into<String>) -> AcpResult<()> {
        self.send(SessionCommand::SetMode {
            mode_id: mode_id.into(),
        })
    }

    /// Answer a pending permission prompt without blocking.
    pub fn respond_permission(
        &self,
        request_id: u64,
        decision: PermissionDecision,
    ) -> AcpResult<()> {
        self.send(SessionCommand::RespondPermission {
            request_id,
            decision,
        })
    }

    /// Answer a pending question without blocking.
    pub fn answer_question(&self, request_id: u64, answer: QuestionAnswer) -> AcpResult<()> {
        self.send(SessionCommand::AnswerQuestion { request_id, answer })
    }

    /// Request graceful shutdown of the session and agent subprocess without
    /// blocking.
    pub fn shutdown(&self) -> AcpResult<()> {
        let _ = self.stop_tx.unbounded_send(());
        self.send(SessionCommand::Shutdown)
    }

    /// Non-blocking poll for the next event (returns `None` if no event is
    /// ready or if the receiver was moved via [`take_events`](Self::take_events)).
    pub fn try_recv_event(&mut self) -> Option<SessionEvent> {
        self.events.as_mut()?.try_recv()
    }

    /// Take ownership of the event receiver so an async UI task can consume
    /// events while another holder retains the command handle.
    pub fn take_events(&mut self) -> Option<SessionEventReceiver> {
        self.events.take()
    }

    /// Signal shutdown and wait for the background worker thread to exit.
    /// Intended for teardown paths or tests, not the UI thread.
    pub fn join(mut self) -> AcpResult<ShutdownReport> {
        let _ = self.shutdown();
        let Some(handle) = self.join_handle.take() else {
            return Err(AcpError::WorkerClosed);
        };
        handle
            .join()
            .map_err(|_| AcpError::ShutdownFailed("session worker thread panicked".to_string()))
    }
}

impl Drop for SessionWorkerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown();
        // Intentionally do not join on Drop so dropping a handle on the UI
        // thread never blocks; the worker thread tears down the subprocess.
    }
}

/// Spawn an installed ACP agent subprocess and drive its session on a dedicated
/// background thread communicating exclusively over non-blocking channels.
pub fn spawn_session_worker(launch: SessionLaunchConfig) -> AcpResult<SessionWorkerHandle> {
    launch.command.validate()?;
    let (process, stdout, stdin) = AcpProcess::spawn(&launch.command)?;
    let command_spec = launch.command.clone();
    let cwd = launch.command.cwd.clone();
    let shutdown_timeout = launch.client.shutdown_timeout;
    let stderr_tail = process.stderr_tail();

    let (cmd_tx, cmd_rx) = mpsc::unbounded();
    let (event_tx, event_rx) = mpsc::unbounded();
    let (stop_tx, stop_rx) = mpsc::unbounded();

    let join_handle = thread::Builder::new()
        .name("zn-acp-worker".to_string())
        .spawn(move || {
            let run_res = block_on(drive_worker(
                stdout,
                stdin,
                launch.client,
                cwd,
                launch.mcp_servers,
                launch.restore,
                Some(command_spec),
                cmd_rx,
                stop_rx,
                event_tx.clone(),
            ));

            let mut report = process.shutdown(shutdown_timeout);
            if let Err(err) = run_res {
                report.error = Some(match report.error.take() {
                    Some(existing) => format!("{existing}; {err}"),
                    None => err.to_string(),
                });
            }
            if report.stderr_tail.is_none() {
                report.stderr_tail = stderr_tail.snapshot();
            }
            let _ = event_tx.unbounded_send(SessionEvent::Closed(report.clone()));
            report
        })
        .map_err(|err| AcpError::SpawnFailed(format!("failed to spawn worker thread: {err}")))?;

    Ok(SessionWorkerHandle {
        cmd_tx,
        events: Some(SessionEventReceiver { rx: event_rx }),
        join_handle: Some(join_handle),
        stop_tx,
    })
}

/// Spawn the same background session worker over caller-supplied async byte
/// streams (useful for custom transports or deterministic integration tests).
pub fn spawn_session_worker_with_streams<R, W>(
    reader: R,
    writer: W,
    client: ClientConfig,
    cwd: PathBuf,
    mcp_servers: Vec<McpServerSpec>,
) -> SessionWorkerHandle
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (cmd_tx, cmd_rx) = mpsc::unbounded();
    let (event_tx, event_rx) = mpsc::unbounded();
    let (stop_tx, stop_rx) = mpsc::unbounded();

    let join_handle = thread::Builder::new()
        .name("zn-acp-worker-stream".to_string())
        .spawn(move || {
            let run_res = block_on(drive_worker(
                reader,
                writer,
                client,
                cwd,
                mcp_servers,
                None,
                None,
                cmd_rx,
                stop_rx,
                event_tx.clone(),
            ));

            let report = ShutdownReport {
                exit_code: Some(0),
                stderr_tail: None,
                forced_kill: false,
                error: run_res.err().map(|e| e.to_string()),
            };
            let _ = event_tx.unbounded_send(SessionEvent::Closed(report.clone()));
            report
        })
        .expect("spawn zn-acp-worker-stream thread");

    SessionWorkerHandle {
        cmd_tx,
        events: Some(SessionEventReceiver { rx: event_rx }),
        join_handle: Some(join_handle),
        stop_tx,
    }
}

/// The result of `work`, or `None` once the handle asks to stop.
async fn unless_stopped<T>(
    work: impl Future<Output = T>,
    stop: &mut mpsc::UnboundedReceiver<()>,
) -> Option<T> {
    let mut work = std::pin::pin!(work.fuse());
    futures::select! {
        done = work => Some(done),
        _ = stop.next().fuse() => None,
    }
}

enum InternalEvent {
    ConfigOptionResult {
        config_id: String,
        value: SessionConfigValue,
        result: AcpResult<Vec<ConfigOptionSummary>>,
    },
    ModeResult {
        mode_id: String,
        result: AcpResult<()>,
    },
    AuthResult { attempt_id: u64, result: AcpResult<()> },
    AuthTimeout { attempt_id: u64 },
    Steered { id: String, joined: bool },
    CloseAck,
    PermissionTimeout(u64),
}

struct ActiveAuth {
    attempt_id: u64,
    cancel: Arc<AtomicBool>,
}

struct PendingPermission {
    tool_call_id: String,
    options: Vec<PermissionOptionSummary>,
    responder: Responder<RequestPermissionResponse>,
    cancelled: Arc<AtomicBool>,
}

const ELICITATION_CREATE: &str = "elicitation/create";

struct PendingQuestion {
    responder: Responder<serde_json::Value>,
    /// Dropped with the entry, which ends the watch for the assistant's cancellation.
    _answered: oneshot::Sender<()>,
}

/// Resolves to the id of a question the assistant cancelled (`$/cancel_request`), or to
/// `None` once the question has its answer.
type Withdrawals = FuturesUnordered<BoxFuture<'static, Option<u64>>>;

/// Send the one answer of a question and tell the host.
fn close_question(
    pending: &mut BTreeMap<u64, PendingQuestion>,
    request_id: u64,
    answer: QuestionAnswer,
    event_tx: &mpsc::UnboundedSender<SessionEvent>,
) {
    let Some(question) = pending.remove(&request_id) else {
        return;
    };
    // Fails only when the connection is gone, and then nobody waits for the answer.
    let _ = question.responder.respond(answer.to_response());
    let _ = event_tx.unbounded_send(SessionEvent::QuestionClosed { request_id, answer });
}

fn cancel_all_questions(
    pending: &mut BTreeMap<u64, PendingQuestion>,
    event_tx: &mpsc::UnboundedSender<SessionEvent>,
) {
    while let Some(&request_id) = pending.keys().next() {
        close_question(pending, request_id, QuestionAnswer::Cancel, event_tx);
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive_worker<R, W>(
    reader: R,
    writer: W,
    config: ClientConfig,
    cwd: PathBuf,
    mcp_servers: Vec<McpServerSpec>,
    mut restore: Option<String>,
    command_spec: Option<AcpCommandSpec>,
    cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
    mut stop_rx: mpsc::UnboundedReceiver<()>,
    event_tx: mpsc::UnboundedSender<SessionEvent>,
) -> AcpResult<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let permission_policy = config.permission_policy;
    let permission_timeout = config.permission_timeout;
    let asks_questions = config.questions;
    let allow_auth_terminal = command_spec.is_some();
    let transport = ByteStreams::new(writer, reader);
    let client_name = config.name.clone();
    let mut inner_err: Option<AcpError> = None;

    // The session whose questions are shown, once there is one.
    let current_session = Arc::new(Mutex::new(None::<String>));
    let guarded_session = current_session.clone();

    let res = Client
        .v1()
        .name(client_name)
        // A question outside this session, or one Zinc never offered to show, is refused
        // here: nothing else would answer it with the protocol's `invalid params`.
        .on_receive_dispatch(
            async move |dispatch: Dispatch<UntypedMessage, UntypedMessage, _>, _cx| {
                let Dispatch::Request(message, responder) = dispatch else {
                    return Ok(Handled::No {
                        message: dispatch,
                        retry: false,
                    });
                };
                let elicits = message.method() == ELICITATION_CREATE;
                let foreign = elicits && {
                    let session = message.params().get("sessionId").and_then(|v| v.as_str());
                    let current = guarded_session.lock().unwrap_or_else(|e| e.into_inner());
                    !asks_questions
                        || session.is_none()
                        || current.as_deref().is_some_and(|id| session != Some(id))
                };
                if foreign {
                    responder.respond_with_error(
                        agent_client_protocol::Error::invalid_params()
                            .data("this client cannot answer that request"),
                    )?;
                    return Ok(Handled::Yes);
                }
                Ok(Handled::No {
                    message: Dispatch::Request(message, responder),
                    retry: false,
                })
            },
            on_receive_dispatch!(),
        )
        .connect_with(transport, async |cx| {
            let started = AcpClient::init_on_with_auth_terminal(cx, config, allow_auth_terminal);
            let client = match unless_stopped(started, &mut stop_rx).await {
                None => return Ok(()),
                Some(Ok(c)) => c,
                Some(Err(e)) => {
                    inner_err = Some(e);
                    return Err(agent_client_protocol::Error::internal_error());
                }
            };

            let caps = client.capabilities().clone();
            let auth_guidance = build_auth_guidance(&caps.auth_methods);
            let _ = event_tx.unbounded_send(SessionEvent::Initialized {
                capabilities: caps.clone(),
                auth_guidance,
            });

            let (internal_tx, internal_rx) = mpsc::unbounded::<InternalEvent>();
            let mut cmd_rx = cmd_rx.fuse();
            let mut internal_rx = internal_rx.fuse();
            let mut next_auth_id: u64 = 1;
            let mut active_auth: Option<ActiveAuth> = None;

            let (mut session, opened) = loop {
                let started = open_session(&client, &cwd, &mcp_servers, &mut restore);
                match unless_stopped(started, &mut stop_rx).await {
                    None => return Ok(()),
                    Some(Ok(s)) => break s,
                    Some(Err(AcpError::AuthRequired { message, .. })) => {
                        emit_auth_required(&event_tx, message, &caps.auth_methods);
                        let retry = loop {
                            let event = {
                                let mut cmd_fut = std::pin::pin!(cmd_rx.next().fuse());
                                let mut int_fut = std::pin::pin!(internal_rx.next().fuse());
                                futures::select! {
                                    cmd = cmd_fut => AuthWaitEvent::Command(cmd),
                                    internal = int_fut => AuthWaitEvent::Internal(internal),
                                }
                            };
                            match event {
                                AuthWaitEvent::Command(Some(SessionCommand::Authenticate {
                                    method_id,
                                })) => {
                                    cancel_active_auth(&mut active_auth);
                                    active_auth = start_auth_attempt(
                                        &client,
                                        &caps.auth_methods,
                                        &method_id,
                                        command_spec.as_ref(),
                                        &mut next_auth_id,
                                        &internal_tx,
                                        &event_tx,
                                    );
                                }
                                AuthWaitEvent::Command(Some(SessionCommand::Cancel)) => {
                                    if active_auth.is_some() {
                                        cancel_active_auth(&mut active_auth);
                                        let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                            operation: "authenticate".to_string(),
                                            code: None,
                                            message: "Sign-in was cancelled.".to_string(),
                                        });
                                    }
                                }
                                AuthWaitEvent::Command(Some(SessionCommand::Shutdown))
                                | AuthWaitEvent::Command(None) => {
                                    cancel_active_auth(&mut active_auth);
                                    return Ok(());
                                }
                                AuthWaitEvent::Command(Some(_)) => {
                                    let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                        operation: "auth_wait".to_string(),
                                        code: None,
                                        message: "Sign in before sending a question.".to_string(),
                                    });
                                }
                                AuthWaitEvent::Internal(Some(InternalEvent::AuthResult {
                                    attempt_id,
                                    result,
                                })) => {
                                    if active_auth.as_ref().is_some_and(|a| a.attempt_id == attempt_id)
                                    {
                                        cancel_active_auth(&mut active_auth);
                                        match result {
                                            Ok(()) => break true,
                                            Err(err) => {
                                                let (code, message) = error_code_and_message(&err);
                                                let _ = event_tx.unbounded_send(
                                                    SessionEvent::ControlError {
                                                        operation: "authenticate".to_string(),
                                                        code,
                                                        message,
                                                    },
                                                );
                                            }
                                        }
                                    }
                                }
                                AuthWaitEvent::Internal(Some(InternalEvent::AuthTimeout {
                                    attempt_id,
                                })) => {
                                    if active_auth.as_ref().is_some_and(|a| a.attempt_id == attempt_id)
                                    {
                                        cancel_active_auth(&mut active_auth);
                                        let _ = event_tx.unbounded_send(
                                            SessionEvent::ControlError {
                                                operation: "authenticate".to_string(),
                                                code: None,
                                                message: "Sign-in timed out after 10 minutes. Try again."
                                                    .to_string(),
                                            },
                                        );
                                    }
                                }
                                AuthWaitEvent::Internal(_) => {}
                            }
                        };
                        if !retry {
                            return Ok(());
                        }
                    }
                    Some(Err(e)) => {
                        inner_err = Some(e);
                        return Err(agent_client_protocol::Error::internal_error());
                    }
                }
            };

            let set_current = |id: &str| {
                *current_session.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.to_owned());
            };
            set_current(&session.session_id().0);
            let _ = event_tx.unbounded_send(SessionEvent::SessionReady {
                session_id: session.session_id().0.to_string(),
                modes: session.modes().cloned(),
                config_options: session.config_options().to_vec(),
                model_options: session.model_options().to_vec(),
            });
            for event in opened {
                let _ = event_tx.unbounded_send(event);
            }
            // Answers that nothing else has to wait for.
            let mut asides: FuturesUnordered<BoxFuture<'static, SessionEvent>> = FuturesUnordered::new();

            let mut pending_questions: BTreeMap<u64, PendingQuestion> = BTreeMap::new();
            let mut next_question_id: u64 = 1;
            let mut withdrawals = Withdrawals::new();
            let mut pending_permissions: BTreeMap<u64, PendingPermission> = BTreeMap::new();
            let mut next_permission_id: u64 = 1;
            let mut prompt_in_flight = false;
            let mut closing = false;
            let supports_close = caps.session_capabilities.close;

            loop {
                let outcome = {
                    let mut read_fut = std::pin::pin!(session.inner.read_update().fuse());
                    let mut cmd_fut = std::pin::pin!(cmd_rx.next().fuse());
                    let mut int_fut = std::pin::pin!(internal_rx.next().fuse());
                    // The answer to a change before what arrived after it: the other way
                    // round, the older list would replace the newer one.
                    futures::select_biased! {
                        internal = int_fut => LoopEvent::Internal(internal),
                        cmd = cmd_fut => LoopEvent::Command(cmd),
                        msg = read_fut => LoopEvent::Session(msg),
                        id = withdrawals.select_next_some() => LoopEvent::Withdrawn(id),
                        event = asides.select_next_some() => LoopEvent::Aside(event),
                    }
                };

                match outcome {
                    LoopEvent::Session(Ok(SessionMessage::Message(dispatch))) => {
                        // Taken by hand: a typed handler would end the session on a
                        // malformed request instead of answering it.
                        let dispatch = match dispatch.into_raw() {
                            Dispatch::Request(message, responder)
                                if message.method() == ELICITATION_CREATE =>
                            {
                                match parse_question(message.params()) {
                                    Ok(question) => {
                                        let request_id = next_question_id;
                                        next_question_id = next_question_id.saturating_add(1);
                                        let (answered, on_answer) = oneshot::channel::<()>();
                                        let cancellation = responder.cancellation();
                                        withdrawals.push(
                                            async move {
                                                let cancelled =
                                                    std::pin::pin!(cancellation.cancelled());
                                                match futures::future::select(cancelled, on_answer)
                                                    .await
                                                {
                                                    futures::future::Either::Left(_) => {
                                                        Some(request_id)
                                                    }
                                                    futures::future::Either::Right(_) => None,
                                                }
                                            }
                                            .boxed(),
                                        );
                                        pending_questions.insert(
                                            request_id,
                                            PendingQuestion {
                                                responder,
                                                _answered: answered,
                                            },
                                        );
                                        let _ =
                                            event_tx.unbounded_send(SessionEvent::QuestionAsked {
                                                request_id,
                                                question,
                                            });
                                    }
                                    Err(refusal) => {
                                        // Fails only when the connection is gone.
                                        let _ = responder.respond_with_error(
                                            agent_client_protocol::Error::invalid_params()
                                                .data(refusal.reason()),
                                        );
                                        let _ = event_tx
                                            .unbounded_send(SessionEvent::QuestionRefused(refusal));
                                    }
                                }
                                continue;
                            }
                            other => other,
                        };
                        let mut emitted: Option<SessionEvent> = None;
                        let mut pending_insert: Option<(u64, PendingPermission)> = None;

                        let dispatch_res = MatchDispatch::new(dispatch)
                            .if_notification(async |notif: SessionNotification| {
                                emitted = Some(map_session_update(notif.update));
                                Ok(())
                            })
                            .await
                            .if_request(async |req: RequestPermissionRequest, responder| {
                                let request_id = next_permission_id;
                                next_permission_id = next_permission_id.saturating_add(1);
                                let tool_call_id = req.tool_call.tool_call_id.0.to_string();
                                let (tool_name, tool_kind) = tool_identity(&req.tool_call);
                                let title = req.tool_call.fields.title.clone();
                                let paths = named_paths(&req.tool_call.fields);
                                let options = req
                                    .options
                                    .iter()
                                    .map(PermissionOptionSummary::from_acp)
                                    .collect::<Vec<_>>();

                                match permission_policy {
                                    PermissionPolicy::DenyAll => {
                                        let (outcome, effective) = resolve_permission_decision(
                                            &options,
                                            &PermissionDecision::Cancelled,
                                        );
                                        responder
                                            .respond(RequestPermissionResponse::new(outcome))?;
                                        emitted = Some(SessionEvent::PermissionRequested {
                                            request_id,
                                            tool_call_id,
                                            tool_name,
                                            tool_kind,
                                            title,
                                            paths,
                                            options,
                                            decision: Some(effective),
                                        });
                                    }
                                    PermissionPolicy::AskHost => {
                                        let cancelled = Arc::new(AtomicBool::new(false));
                                        schedule_permission_timeout(
                                            request_id,
                                            permission_timeout,
                                            cancelled.clone(),
                                            internal_tx.clone(),
                                        );
                                        pending_insert = Some((
                                            request_id,
                                            PendingPermission {
                                                tool_call_id: tool_call_id.clone(),
                                                options: options.clone(),
                                                responder,
                                                cancelled,
                                            },
                                        ));
                                        emitted = Some(SessionEvent::PermissionRequested {
                                            request_id,
                                            tool_call_id,
                                            tool_name,
                                            tool_kind,
                                            title,
                                            paths,
                                            options,
                                            decision: None,
                                        });
                                    }
                                }
                                Ok(())
                            })
                            .await
                            .otherwise_ignore();

                        if let Err(err) = dispatch_res {
                            cancel_all_pending(&mut pending_permissions, &event_tx);
                            cancel_all_questions(&mut pending_questions, &event_tx);
                            inner_err = Some(AcpError::from(err));
                            return Err(agent_client_protocol::Error::internal_error());
                        }
                        if let Some((id, pending)) = pending_insert {
                            pending_permissions.insert(id, pending);
                        }
                        if let Some(ev) = emitted {
                            session.apply_event_state(&ev);
                            let _ = event_tx.unbounded_send(ev);
                        }
                    }
                    LoopEvent::Session(Ok(SessionMessage::PromptResponse(res))) => {
                        prompt_in_flight = false;
                        match res {
                            Ok(resp) => {
                                // A turn that ended normally may leave a question the
                                // assistant asked without waiting; a stopped one may not.
                                if resp.stop_reason == StopReason::Cancelled {
                                    cancel_all_questions(&mut pending_questions, &event_tx);
                                }
                                let _ = event_tx.unbounded_send(SessionEvent::PromptComplete {
                                    stop_reason: resp.stop_reason,
                                });
                            }
                            Err(err) => {
                                cancel_all_questions(&mut pending_questions, &event_tx);
                                let code = i32::from(err.code);
                                if code == -32000 {
                                    emit_auth_required(
                                        &event_tx,
                                        err.message.clone(),
                                        &caps.auth_methods,
                                    );
                                }
                                let _ = event_tx.unbounded_send(SessionEvent::PromptError {
                                    code,
                                    message: error_message(err),
                                });
                            }
                        }
                    }
                    LoopEvent::Session(Ok(_)) => {
                        let _ = event_tx.unbounded_send(SessionEvent::OtherUpdate);
                    }
                    LoopEvent::Session(Err(err)) => {
                        cancel_all_pending(&mut pending_permissions, &event_tx);
                        cancel_all_questions(&mut pending_questions, &event_tx);
                        if closing {
                            return Ok(());
                        }
                        let mapped = AcpError::from(err);
                        if matches!(mapped, AcpError::Protocol { .. }) {
                            // Stream closure during normal agent exit is common.
                            return Ok(());
                        }
                        inner_err = Some(mapped);
                        return Err(agent_client_protocol::Error::internal_error());
                    }
                    LoopEvent::Command(Some(cmd)) => match cmd {
                        SessionCommand::Authenticate { method_id } => {
                            cancel_active_auth(&mut active_auth);
                            active_auth = start_auth_attempt(
                                &client,
                                &caps.auth_methods,
                                &method_id,
                                command_spec.as_ref(),
                                &mut next_auth_id,
                                &internal_tx,
                                &event_tx,
                            );
                        }
                        SessionCommand::Prompt(text) => {
                            if prompt_in_flight {
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "prompt".to_string(),
                                    code: None,
                                    message: "a prompt turn is already in progress".to_string(),
                                });
                            } else if let Err(err) = session.send_prompt(text) {
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "prompt".to_string(),
                                    code: None,
                                    message: err.to_string(),
                                });
                            } else {
                                prompt_in_flight = true;
                            }
                        }
                        SessionCommand::PromptParts(parts) => {
                            if prompt_in_flight {
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "prompt".to_string(),
                                    code: None,
                                    message: "a prompt turn is already in progress".to_string(),
                                });
                            } else if let Err(err) = session.send_prompt_parts(
                                &parts,
                                caps.prompt_capabilities.image,
                            ) {
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "prompt".to_string(),
                                    code: None,
                                    message: err.to_string(),
                                });
                            } else {
                                prompt_in_flight = true;
                            }
                        }
                        SessionCommand::Steer { id, parts } => {
                            let tx = internal_tx.clone();
                            let asked = id.clone();
                            let sent = session
                                .steering_request(&parts, caps.prompt_capabilities.image)
                                .and_then(|req| {
                                    session
                                        .inner
                                        .connection()
                                        .send_request(req)
                                        .on_receiving_result(async move |res| {
                                            let joined = res.is_ok_and(|r| {
                                                matches!(r["outcome"].as_str(), Some("injected" | "startedNewTurn"))
                                            });
                                            let _ = tx.unbounded_send(InternalEvent::Steered {
                                                id: asked,
                                                joined,
                                            });
                                            Ok(())
                                        })
                                        .map_err(AcpError::from)
                                });
                            if sent.is_err() {
                                let _ = event_tx
                                    .unbounded_send(SessionEvent::Steered { id, joined: false });
                            }
                        }
                        SessionCommand::Cancel => {
                            cancel_all_pending(&mut pending_permissions, &event_tx);
                            cancel_all_questions(&mut pending_questions, &event_tx);
                            if active_auth.is_some() {
                                cancel_active_auth(&mut active_auth);
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "authenticate".to_string(),
                                    code: None,
                                    message: "Sign-in was cancelled.".to_string(),
                                });
                            }
                            if prompt_in_flight
                                && let Err(err) = session.cancel()
                            {
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "cancel".to_string(),
                                    code: None,
                                    message: err.to_string(),
                                });
                            }
                        }
                        SessionCommand::SetConfigOption { config_id, value } => {
                            let req = SetSessionConfigOptionRequest::new(
                                session.session_id().clone(),
                                config_id.clone(),
                                value.to_acp(),
                            );
                            let tx = internal_tx.clone();
                            if let Err(err) = session
                                .inner
                                .connection()
                                .send_request(req)
                                .on_receiving_result(async move |res| {
                                    let mapped = res
                                        .map(|r| {
                                            ConfigOptionSummary::from_acp_slice(&r.config_options)
                                        })
                                        .map_err(AcpError::from);
                                    let _ = tx.unbounded_send(InternalEvent::ConfigOptionResult {
                                        config_id,
                                        value,
                                        result: mapped,
                                    });
                                    Ok(())
                                })
                            {
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "set_config_option".to_string(),
                                    code: None,
                                    message: err.to_string(),
                                });
                            }
                        }
                        SessionCommand::SetMode { mode_id } => {
                            let req = SetSessionModeRequest::new(
                                session.session_id().clone(),
                                mode_id.clone(),
                            );
                            let tx = internal_tx.clone();
                            if let Err(err) = session
                                .inner
                                .connection()
                                .send_request(req)
                                .on_receiving_result(async move |res| {
                                    let result = res.map(|_| ()).map_err(AcpError::from);
                                    let _ = tx.unbounded_send(InternalEvent::ModeResult {
                                        mode_id,
                                        result,
                                    });
                                    Ok(())
                                })
                            {
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "set_mode".to_string(),
                                    code: None,
                                    message: err.to_string(),
                                });
                            }
                        }
                        SessionCommand::RespondPermission {
                            request_id,
                            decision,
                        } => {
                            if let Some(pending) = pending_permissions.remove(&request_id) {
                                pending.cancelled.store(true, Ordering::Release);
                                let (outcome, effective) =
                                    resolve_permission_decision(&pending.options, &decision);
                                let _ = pending
                                    .responder
                                    .respond(RequestPermissionResponse::new(outcome));
                                let _ = event_tx.unbounded_send(SessionEvent::PermissionResolved {
                                    request_id,
                                    tool_call_id: pending.tool_call_id,
                                    decision: effective,
                                });
                            }
                        }
                        SessionCommand::AnswerQuestion { request_id, answer } => {
                            close_question(&mut pending_questions, request_id, answer, &event_tx);
                        }
                        SessionCommand::ListSessions => {
                            let listed =
                                AcpClient::list_sessions(client.connection().clone(), cwd.clone());
                            asides.push(
                                async move {
                                    SessionEvent::SessionsListed(listed.await.map_err(|e| e.to_string()))
                                }
                                .boxed(),
                            );
                        }
                        SessionCommand::DeleteSession { session_id } => {
                            let deleted = AcpClient::delete_session(
                                client.connection().clone(),
                                session_id.clone(),
                            );
                            asides.push(
                                async move {
                                    SessionEvent::SessionDeleted {
                                        session_id,
                                        result: deleted.await.map_err(|e| e.to_string()),
                                    }
                                }
                                .boxed(),
                            );
                        }
                        SessionCommand::Shutdown => {
                            cancel_active_auth(&mut active_auth);
                            cancel_all_pending(&mut pending_permissions, &event_tx);
                            cancel_all_questions(&mut pending_questions, &event_tx);
                            if prompt_in_flight {
                                let _ = session.cancel();
                            }
                            if supports_close && !closing {
                                closing = true;
                                let req = CloseSessionRequest::new(session.session_id().clone());
                                let tx = internal_tx.clone();
                                if session
                                    .inner
                                    .connection()
                                    .send_request(req)
                                    .on_receiving_result(async move |_| {
                                        let _ = tx.unbounded_send(InternalEvent::CloseAck);
                                        Ok(())
                                    })
                                    .is_err()
                                {
                                    return Ok(());
                                }
                                schedule_close_fallback(
                                    Duration::from_millis(250),
                                    internal_tx.clone(),
                                );
                            } else {
                                return Ok(());
                            }
                        }
                    },
                    LoopEvent::Command(None) => {
                        cancel_active_auth(&mut active_auth);
                        cancel_all_pending(&mut pending_permissions, &event_tx);
                        cancel_all_questions(&mut pending_questions, &event_tx);
                        if prompt_in_flight {
                            let _ = session.cancel();
                        }
                        return Ok(());
                    }
                    LoopEvent::Internal(Some(InternalEvent::AuthResult { attempt_id, result })) => {
                        if active_auth.as_ref().is_some_and(|a| a.attempt_id == attempt_id) {
                            cancel_active_auth(&mut active_auth);
                            match result {
                                Ok(()) => match unless_stopped(
                                    client.start_session(&cwd, &mcp_servers),
                                    &mut stop_rx,
                                )
                                .await
                                {
                                    None => return Ok(()),
                                    Some(Ok(new_session)) => {
                                        prompt_in_flight = false;
                                        cancel_all_questions(&mut pending_questions, &event_tx);
                                        session = new_session;
                                        set_current(&session.session_id().0);
                                        let _ = event_tx.unbounded_send(
                                            SessionEvent::SessionReady {
                                                session_id: session.session_id().0.to_string(),
                                                modes: session.modes().cloned(),
                                                config_options: session.config_options().to_vec(),
                                                model_options: session.model_options().to_vec(),
                                            },
                                        );
                                    }
                                    Some(Err(AcpError::AuthRequired { message, .. })) => {
                                        emit_auth_required(&event_tx, message, &caps.auth_methods);
                                    }
                                    Some(Err(err)) => {
                                        let (code, message) = error_code_and_message(&err);
                                        let _ =
                                            event_tx.unbounded_send(SessionEvent::ControlError {
                                                operation: "authenticate".to_string(),
                                                code,
                                                message,
                                            });
                                    }
                                },
                                Err(err) => {
                                    let (code, message) = error_code_and_message(&err);
                                    let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                        operation: "authenticate".to_string(),
                                        code,
                                        message,
                                    });
                                }
                            }
                        }
                    }
                    LoopEvent::Internal(Some(InternalEvent::AuthTimeout { attempt_id })) => {
                        if active_auth.as_ref().is_some_and(|a| a.attempt_id == attempt_id) {
                            cancel_active_auth(&mut active_auth);
                            let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                operation: "authenticate".to_string(),
                                code: None,
                                message: "Sign-in timed out after 10 minutes. Try again."
                                    .to_string(),
                            });
                        }
                    }
                    LoopEvent::Internal(Some(InternalEvent::ConfigOptionResult {
                        config_id,
                        value,
                        result,
                    })) => {
                        match result {
                            Ok(config_options) => {
                                let model_options = extract_model_options(&config_options);
                                let ev = SessionEvent::ConfigOptionsUpdated {
                                    config_options,
                                    model_options,
                                };
                                session.apply_event_state(&ev);
                                let _ = event_tx.unbounded_send(ev);
                                let _ = event_tx.unbounded_send(SessionEvent::SettingChanged {
                                    config_id: Some(config_id),
                                    value,
                                });
                            }
                            Err(err) => {
                                let (code, message) = error_code_and_message(&err);
                                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                    operation: "set_config_option".to_string(),
                                    code,
                                    message,
                                });
                            }
                        }
                    }
                    LoopEvent::Internal(Some(InternalEvent::Steered { id, joined })) => {
                        let _ = event_tx.unbounded_send(SessionEvent::Steered { id, joined });
                    }
                    LoopEvent::Internal(Some(InternalEvent::ModeResult { mode_id, result })) => match result
                    {
                        Ok(()) => {
                            let ev = SessionEvent::ModeUpdated {
                                current_mode_id: mode_id.clone(),
                            };
                            session.apply_event_state(&ev);
                            let _ = event_tx.unbounded_send(ev);
                            let _ = event_tx.unbounded_send(SessionEvent::SettingChanged {
                                config_id: None,
                                value: SessionConfigValue::ValueId(mode_id),
                            });
                        }
                        Err(err) => {
                            let (code, message) = error_code_and_message(&err);
                            let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                                operation: "set_mode".to_string(),
                                code,
                                message,
                            });
                        }
                    },
                    LoopEvent::Internal(Some(InternalEvent::PermissionTimeout(request_id))) => {
                        if let Some(pending) = pending_permissions.remove(&request_id) {
                            let (outcome, effective) = resolve_permission_decision(
                                &pending.options,
                                &PermissionDecision::Cancelled,
                            );
                            let _ = pending
                                .responder
                                .respond(RequestPermissionResponse::new(outcome));
                            let _ = event_tx.unbounded_send(SessionEvent::PermissionResolved {
                                request_id,
                                tool_call_id: pending.tool_call_id,
                                decision: effective,
                            });
                        }
                    }
                    LoopEvent::Internal(Some(InternalEvent::CloseAck)) => {
                        return Ok(());
                    }
                    LoopEvent::Internal(None) => {}
                    LoopEvent::Withdrawn(Some(request_id)) => {
                        close_question(
                            &mut pending_questions,
                            request_id,
                            QuestionAnswer::Cancel,
                            &event_tx,
                        );
                    }
                    LoopEvent::Withdrawn(None) => {}
                    LoopEvent::Aside(event) => {
                        let _ = event_tx.unbounded_send(event);
                    }
                }
            }
        })
        .await;

    match res {
        Ok(()) => Ok(()),
        Err(sdk_err) => Err(inner_err.unwrap_or_else(|| AcpError::from(sdk_err))),
    }
}

/// Opens the conversation to go on with, or a new one when there is none or it is gone. Also
/// returns what to tell the host once the session is ready.
async fn open_session(
    client: &AcpClient,
    cwd: &Path,
    mcp_servers: &[McpServerSpec],
    restore: &mut Option<String>,
) -> AcpResult<(AcpSessionHandle, Vec<SessionEvent>)> {
    let mut events = Vec::new();
    if let Some(id) = restore.as_deref() {
        let loaded = if client.capabilities().load_session {
            client.load_session(id, cwd, mcp_servers).await
        } else {
            Err(AcpError::InvalidConfig("the assistant cannot open earlier chats".to_owned()))
        };
        match loaded {
            Ok(mut session) => {
                *restore = None;
                let (messages, news) = session.take_replay().await?;
                events.push(SessionEvent::Replayed(messages));
                events.extend(news);
                return Ok((session, events));
            }
            // It is opened after signing in.
            Err(err @ AcpError::AuthRequired { .. }) => return Err(err),
            Err(err) => {
                *restore = None;
                events.push(SessionEvent::RestoreFailed(err.to_string()));
            }
        }
    }
    Ok((client.start_session(cwd, mcp_servers).await?, events))
}

enum AuthWaitEvent {
    Command(Option<SessionCommand>),
    Internal(Option<InternalEvent>),
}

enum LoopEvent {
    Session(Result<SessionMessage, agent_client_protocol::Error>),
    Command(Option<SessionCommand>),
    Internal(Option<InternalEvent>),
    Withdrawn(Option<u64>),
    Aside(SessionEvent),
}

fn emit_auth_required(
    event_tx: &mpsc::UnboundedSender<SessionEvent>,
    raw_message: String,
    all_methods: &[AuthMethodSummary],
) {
    let (methods, env_only_message) = filter_auth_methods(all_methods);
    let _ = event_tx.unbounded_send(SessionEvent::AuthRequired {
        message: env_only_message.unwrap_or(raw_message),
        methods,
    });
}

fn cancel_active_auth(active: &mut Option<ActiveAuth>) {
    if let Some(auth) = active.take() {
        auth.cancel.store(true, Ordering::Release);
    }
}

fn start_auth_attempt(
    client: &AcpClient,
    all_methods: &[AuthMethodSummary],
    method_id: &str,
    command_spec: Option<&AcpCommandSpec>,
    next_auth_id: &mut u64,
    internal_tx: &mpsc::UnboundedSender<InternalEvent>,
    event_tx: &mpsc::UnboundedSender<SessionEvent>,
) -> Option<ActiveAuth> {
    let Some(method) = all_methods.iter().find(|m| m.id == method_id) else {
        let _ = event_tx.unbounded_send(SessionEvent::ControlError {
            operation: "authenticate".to_string(),
            code: None,
            message: "That sign-in method is not available for this assistant.".to_string(),
        });
        return None;
    };

    match method.kind {
        AuthKind::AgentAuthenticate => {
            let attempt_id = *next_auth_id;
            *next_auth_id = next_auth_id.saturating_add(1);
            let cancel = Arc::new(AtomicBool::new(false));
            schedule_auth_timeout(attempt_id, AUTH_TIMEOUT, cancel.clone(), internal_tx.clone());
            let req = AuthenticateRequest::new(method.id.clone());
            let tx = internal_tx.clone();
            if let Err(err) = client
                .connection()
                .send_request(req)
                .on_receiving_result(async move |res| {
                    let mapped = res.map(|_| ()).map_err(AcpError::from);
                    let _ = tx.unbounded_send(InternalEvent::AuthResult {
                        attempt_id,
                        result: mapped,
                    });
                    Ok(())
                })
            {
                cancel.store(true, Ordering::Release);
                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                    operation: "authenticate".to_string(),
                    code: None,
                    message: err.to_string(),
                });
                return None;
            }
            Some(ActiveAuth { attempt_id, cancel })
        }
        AuthKind::TerminalInteractive => {
            let Some(spec) = command_spec.cloned() else {
                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                    operation: "authenticate".to_string(),
                    code: None,
                    message: "This sign-in method needs a program path to open a terminal window."
                        .to_string(),
                });
                return None;
            };
            let attempt_id = *next_auth_id;
            *next_auth_id = next_auth_id.saturating_add(1);
            let cancel = Arc::new(AtomicBool::new(false));
            let thread_cancel = cancel.clone();
            let method_args = method.args.clone();
            let method_env = method.env.clone();
            let tx = internal_tx.clone();
            let spawned = thread::Builder::new()
                .name("zn-acp-term-auth".to_string())
                .spawn(move || {
                    let result = run_terminal_auth(
                        &spec,
                        &method_args,
                        &method_env,
                        &thread_cancel,
                        AUTH_TIMEOUT,
                    );
                    let _ = tx.unbounded_send(InternalEvent::AuthResult { attempt_id, result });
                });
            if let Err(err) = spawned {
                cancel.store(true, Ordering::Release);
                let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                    operation: "authenticate".to_string(),
                    code: None,
                    message: format!("Could not start sign-in window: {err}"),
                });
                return None;
            }
            Some(ActiveAuth { attempt_id, cancel })
        }
        AuthKind::EnvVar => {
            let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                operation: "authenticate".to_string(),
                code: None,
                message: format!(
                    "Set the API key environment variable for \"{}\" outside Zinc, then connect again.",
                    method.name
                ),
            });
            None
        }
        AuthKind::Unknown => {
            let _ = event_tx.unbounded_send(SessionEvent::ControlError {
                operation: "authenticate".to_string(),
                code: None,
                message: "Zinc does not know how to run that sign-in method.".to_string(),
            });
            None
        }
    }
}

fn schedule_auth_timeout(
    attempt_id: u64,
    timeout: Duration,
    cancelled: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<InternalEvent>,
) {
    let _ = thread::Builder::new()
        .name("zn-acp-auth-timer".to_string())
        .spawn(move || {
            let slice = Duration::from_millis(50);
            let mut remaining = timeout;
            while !remaining.is_zero() {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                let step = remaining.min(slice);
                thread::sleep(step);
                remaining = remaining.saturating_sub(step);
            }
            if !cancelled.load(Ordering::Acquire) {
                let _ = tx.unbounded_send(InternalEvent::AuthTimeout { attempt_id });
            }
        });
}

fn run_terminal_auth(
    base: &AcpCommandSpec,
    extra_args: &[String],
    extra_env: &BTreeMap<String, String>,
    cancel: &AtomicBool,
    timeout: Duration,
) -> AcpResult<()> {
    let mut spec = base.clone();
    spec.argv.extend(extra_args.iter().cloned());
    for (k, v) in extra_env {
        spec.env_overrides.insert(k.clone(), v.clone());
    }
    spec.validate()?;

    let mut command = build_terminal_command(&spec)?;
    let mut child = command.spawn().map_err(|err| {
        AcpError::SpawnFailed(format!("Could not open a terminal window to sign in: {err}"))
    })?;

    let deadline = Instant::now() + timeout;
    loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AcpError::Cancelled);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AcpError::Protocol {
                code: -32000,
                message: "Sign-in timed out after 10 minutes. Try again.".to_string(),
            });
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let msg = match status.code() {
                    Some(code) => format!("Sign-in did not finish (exit code {code})."),
                    None => "Sign-in did not finish.".to_string(),
                };
                return Err(AcpError::AuthRequired {
                    method_count: 0,
                    message: msg,
                });
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(AcpError::Io(err));
            }
        }
    }
}

/// Builds a command that launches `spec.executable` with `spec.argv` in a visible
/// OS terminal window, passing program and arguments separately (never via a shell string).
#[cfg(windows)]
fn build_terminal_command(spec: &AcpCommandSpec) -> AcpResult<Command> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let mut cmd = Command::new(&spec.executable);
    cmd.args(&spec.argv)
        .current_dir(&spec.cwd)
        .envs(&spec.env_overrides)
        .creation_flags(CREATE_NEW_CONSOLE);
    Ok(cmd)
}

#[cfg(target_os = "macos")]
fn build_terminal_command(spec: &AcpCommandSpec) -> AcpResult<Command> {
    let mut script_lines = vec!["#!/bin/sh".to_string()];
    let mut exec_parts = Vec::with_capacity(1 + spec.argv.len());
    exec_parts.push(posix_single_quote(&spec.executable.to_string_lossy()));
    for arg in &spec.argv {
        exec_parts.push(posix_single_quote(arg));
    }
    script_lines.push(format!("cd {}", posix_single_quote(&spec.cwd.to_string_lossy())));
    for (k, v) in &spec.env_overrides {
        script_lines.push(format!("export {k}={}", posix_single_quote(v)));
    }
    script_lines.push(format!("exec {}", exec_parts.join(" ")));
    let script_path = std::env::temp_dir().join(format!(
        "zn-acp-login-{}-{}.command",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&script_path, script_lines.join("\n"))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))?;
    let mut cmd = Command::new("/usr/bin/open");
    cmd.args(["-W", "-a", "Terminal"]).arg(&script_path);
    Ok(cmd)
}

#[cfg(target_os = "macos")]
fn posix_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn build_terminal_command(spec: &AcpCommandSpec) -> AcpResult<Command> {
    let candidates: &[(&str, &str)] = &[
        ("x-terminal-emulator", "-e"),
        ("gnome-terminal", "--"),
        ("konsole", "-e"),
        ("xfce4-terminal", "-e"),
        ("alacritty", "-e"),
        ("kitty", "--"),
        ("xterm", "-e"),
    ];
    let path_var = std::env::var_os("PATH");
    for &(term, flag) in candidates {
        let found = path_var.as_deref().and_then(|paths| {
            std::env::split_paths(paths)
                .map(|dir| dir.join(term))
                .find(|p| p.is_file())
        });
        if let Some(term_path) = found {
            let mut cmd = Command::new(term_path);
            cmd.arg(flag)
                .arg(&spec.executable)
                .args(&spec.argv)
                .current_dir(&spec.cwd)
                .envs(&spec.env_overrides);
            return Ok(cmd);
        }
    }
    Err(AcpError::SpawnFailed(
        "No terminal program was found on this computer to open sign-in.".to_string(),
    ))
}

fn cancel_all_pending(
    pending_permissions: &mut BTreeMap<u64, PendingPermission>,
    event_tx: &mpsc::UnboundedSender<SessionEvent>,
) {
    let entries = std::mem::take(pending_permissions);
    for (request_id, pending) in entries {
        pending.cancelled.store(true, Ordering::Release);
        let (outcome, effective) =
            resolve_permission_decision(&pending.options, &PermissionDecision::Cancelled);
        let _ = pending
            .responder
            .respond(RequestPermissionResponse::new(outcome));
        let _ = event_tx.unbounded_send(SessionEvent::PermissionResolved {
            request_id,
            tool_call_id: pending.tool_call_id,
            decision: effective,
        });
    }
}

fn error_code_and_message(err: &AcpError) -> (Option<i32>, String) {
    match err {
        AcpError::Protocol { code, message } => (Some(*code), message.clone()),
        AcpError::AuthRequired { message, .. } => (Some(-32000), message.clone()),
        other => (None, other.to_string()),
    }
}

fn schedule_permission_timeout(
    request_id: u64,
    timeout: Duration,
    cancelled: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<InternalEvent>,
) {
    let _ = thread::Builder::new()
        .name("zn-acp-perm-timer".to_string())
        .spawn(move || {
            let slice = Duration::from_millis(25);
            let mut remaining = timeout;
            while !remaining.is_zero() {
                if cancelled.load(Ordering::Acquire) {
                    return;
                }
                let step = remaining.min(slice);
                thread::sleep(step);
                remaining = remaining.saturating_sub(step);
            }
            if !cancelled.load(Ordering::Acquire) {
                let _ = tx.unbounded_send(InternalEvent::PermissionTimeout(request_id));
            }
        });
}

fn schedule_close_fallback(timeout: Duration, tx: mpsc::UnboundedSender<InternalEvent>) {
    let _ = thread::Builder::new()
        .name("zn-acp-close-timer".to_string())
        .spawn(move || {
            thread::sleep(timeout);
            let _ = tx.unbounded_send(InternalEvent::CloseAck);
        });
}
