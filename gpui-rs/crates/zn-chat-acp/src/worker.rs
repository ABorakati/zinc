use std::collections::BTreeMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use agent_client_protocol::util::MatchDispatch;
use agent_client_protocol::v1::SessionMessage;
use agent_client_protocol::v1::schema::{
    CloseSessionRequest, RequestPermissionRequest, RequestPermissionResponse, SessionNotification,
    SetSessionConfigOptionRequest, SetSessionModeRequest,
};
use agent_client_protocol::{ByteStreams, Client, Responder};
use futures::Stream;
use futures::channel::mpsc;
use futures::executor::block_on;
use futures::future::FutureExt as _;
use futures::io::{AsyncRead, AsyncWrite};
use futures::stream::StreamExt as _;

use crate::client::{AcpClient, map_session_update, resolve_permission_decision, tool_identity};
use crate::error::{AcpError, AcpResult};
use crate::policy::{PermissionPolicy, build_auth_guidance};
use crate::runner::{AcpCommandSpec, AcpProcess};
use crate::types::{
    ClientConfig, ConfigOptionSummary, McpServerSpec, PermissionDecision, PermissionOptionSummary,
    SessionConfigValue, SessionEvent, ShutdownReport, extract_model_options,
};

/// Configuration required to spawn a background ACP session worker bound to an
/// installed agent command.
#[derive(Debug, Clone)]
pub struct SessionLaunchConfig {
    pub command: AcpCommandSpec,
    pub client: ClientConfig,
    pub mcp_servers: Vec<McpServerSpec>,
}

/// Non-blocking commands sent from the UI/host to the background session
/// worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCommand {
    /// Start a prompt turn (`session/prompt`).
    Prompt(String),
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
}

impl SessionWorkerHandle {
    /// Send a raw command without blocking the calling thread.
    pub fn send(&self, cmd: SessionCommand) -> AcpResult<()> {
        self.cmd_tx
            .unbounded_send(cmd)
            .map_err(|_| AcpError::WorkerClosed)
    }

    /// Queue a plain-text prompt turn without blocking.
    pub fn prompt(&self, text: impl Into<String>) -> AcpResult<()> {
        self.send(SessionCommand::Prompt(text.into()))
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

    /// Request graceful shutdown of the session and agent subprocess without
    /// blocking.
    pub fn shutdown(&self) -> AcpResult<()> {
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
        let _ = self.cmd_tx.unbounded_send(SessionCommand::Shutdown);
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
        let _ = self.cmd_tx.unbounded_send(SessionCommand::Shutdown);
        // Intentionally do not join on Drop so dropping a handle on the UI
        // thread never blocks; the worker thread tears down the subprocess.
    }
}

/// Spawn an installed ACP agent subprocess and drive its session on a dedicated
/// background thread communicating exclusively over non-blocking channels.
pub fn spawn_session_worker(launch: SessionLaunchConfig) -> AcpResult<SessionWorkerHandle> {
    launch.command.validate()?;
    let (process, stdout, stdin) = AcpProcess::spawn(&launch.command)?;
    let cwd = launch.command.cwd.clone();
    let shutdown_timeout = launch.client.shutdown_timeout;
    let stderr_tail = process.stderr_tail();

    let (cmd_tx, cmd_rx) = mpsc::unbounded();
    let (event_tx, event_rx) = mpsc::unbounded();

    let join_handle = thread::Builder::new()
        .name("zn-acp-worker".to_string())
        .spawn(move || {
            let run_res = block_on(drive_worker(
                stdout,
                stdin,
                launch.client,
                cwd,
                launch.mcp_servers,
                cmd_rx,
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

    let join_handle = thread::Builder::new()
        .name("zn-acp-worker-stream".to_string())
        .spawn(move || {
            let run_res = block_on(drive_worker(
                reader,
                writer,
                client,
                cwd,
                mcp_servers,
                cmd_rx,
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
    }
}

enum InternalEvent {
    ConfigOptionResult(AcpResult<Vec<ConfigOptionSummary>>),
    ModeResult(AcpResult<String>),
    CloseAck,
    PermissionTimeout(u64),
}

struct PendingPermission {
    tool_call_id: String,
    options: Vec<PermissionOptionSummary>,
    responder: Responder<RequestPermissionResponse>,
    cancelled: Arc<AtomicBool>,
}

async fn drive_worker<R, W>(
    reader: R,
    writer: W,
    config: ClientConfig,
    cwd: PathBuf,
    mcp_servers: Vec<McpServerSpec>,
    cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
    event_tx: mpsc::UnboundedSender<SessionEvent>,
) -> AcpResult<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let permission_policy = config.permission_policy;
    let permission_timeout = config.permission_timeout;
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

            let caps = client.capabilities().clone();
            let auth_guidance = build_auth_guidance(&caps.auth_methods);
            let _ = event_tx.unbounded_send(SessionEvent::Initialized {
                capabilities: caps.clone(),
                auth_guidance: auth_guidance.clone(),
            });

            let mut session = match client.start_session(&cwd, &mcp_servers).await {
                Ok(s) => s,
                Err(AcpError::AuthRequired { message, .. }) => {
                    let _ = event_tx.unbounded_send(SessionEvent::AuthRequired {
                        message: message.clone(),
                        guidance: auth_guidance,
                    });
                    inner_err = Some(AcpError::AuthRequired {
                        method_count: caps.auth_methods.len(),
                        message,
                    });
                    return Err(agent_client_protocol::Error::internal_error());
                }
                Err(e) => {
                    inner_err = Some(e);
                    return Err(agent_client_protocol::Error::internal_error());
                }
            };

            let _ = event_tx.unbounded_send(SessionEvent::SessionReady {
                session_id: session.session_id().0.to_string(),
                modes: session.modes().cloned(),
                config_options: session.config_options().to_vec(),
                model_options: session.model_options().to_vec(),
            });

            let (internal_tx, internal_rx) = mpsc::unbounded::<InternalEvent>();
            let mut cmd_rx = cmd_rx.fuse();
            let mut internal_rx = internal_rx.fuse();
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
                    futures::select! {
                        msg = read_fut => LoopEvent::Session(msg),
                        cmd = cmd_fut => LoopEvent::Command(cmd),
                        internal = int_fut => LoopEvent::Internal(internal),
                    }
                };

                match outcome {
                    LoopEvent::Session(Ok(SessionMessage::Message(dispatch))) => {
                        let mut emitted: Option<SessionEvent> = None;
                        let mut pending_insert: Option<(u64, PendingPermission)> = None;

                        let dispatch_res = MatchDispatch::new(dispatch.into_raw())
                            .if_notification(async |notif: SessionNotification| {
                                emitted = Some(map_session_update(notif.update));
                                Ok(())
                            })
                            .await
                            .if_request(async |req: RequestPermissionRequest, responder| {
                                let request_id = next_permission_id;
                                next_permission_id = next_permission_id.saturating_add(1);
                                let tool_call_id = req.tool_call.tool_call_id.0.to_string();
                                let (tool_name, tool_kind) = tool_identity(&req.tool_call.fields);
                                let title = req.tool_call.fields.title.clone();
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
                                let _ = event_tx.unbounded_send(SessionEvent::PromptComplete {
                                    stop_reason: resp.stop_reason,
                                });
                            }
                            Err(err) => {
                                let code = i32::from(err.code);
                                if code == -32000 {
                                    let _ = event_tx.unbounded_send(SessionEvent::AuthRequired {
                                        message: err.message.clone(),
                                        guidance: build_auth_guidance(&caps.auth_methods),
                                    });
                                }
                                let _ = event_tx.unbounded_send(SessionEvent::PromptError {
                                    code,
                                    message: err.message,
                                });
                            }
                        }
                    }
                    LoopEvent::Session(Ok(_)) => {
                        let _ = event_tx.unbounded_send(SessionEvent::OtherUpdate);
                    }
                    LoopEvent::Session(Err(err)) => {
                        cancel_all_pending(&mut pending_permissions, &event_tx);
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
                        SessionCommand::Cancel => {
                            cancel_all_pending(&mut pending_permissions, &event_tx);
                            if let Err(err) = session.cancel() {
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
                                config_id,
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
                                    let _ = tx
                                        .unbounded_send(InternalEvent::ConfigOptionResult(mapped));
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
                                    let mapped = res.map(|_| mode_id).map_err(AcpError::from);
                                    let _ = tx.unbounded_send(InternalEvent::ModeResult(mapped));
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
                        SessionCommand::Shutdown => {
                            cancel_all_pending(&mut pending_permissions, &event_tx);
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
                        cancel_all_pending(&mut pending_permissions, &event_tx);
                        if prompt_in_flight {
                            let _ = session.cancel();
                        }
                        return Ok(());
                    }
                    LoopEvent::Internal(Some(InternalEvent::ConfigOptionResult(res))) => {
                        match res {
                            Ok(config_options) => {
                                let model_options = extract_model_options(&config_options);
                                let ev = SessionEvent::ConfigOptionsUpdated {
                                    config_options,
                                    model_options,
                                };
                                session.apply_event_state(&ev);
                                let _ = event_tx.unbounded_send(ev);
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
                    LoopEvent::Internal(Some(InternalEvent::ModeResult(res))) => match res {
                        Ok(current_mode_id) => {
                            let ev = SessionEvent::ModeUpdated { current_mode_id };
                            session.apply_event_state(&ev);
                            let _ = event_tx.unbounded_send(ev);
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
                }
            }
        })
        .await;

    match res {
        Ok(()) => Ok(()),
        Err(sdk_err) => Err(inner_err.unwrap_or_else(|| AcpError::from(sdk_err))),
    }
}

enum LoopEvent {
    Session(Result<SessionMessage, agent_client_protocol::Error>),
    Command(Option<SessionCommand>),
    Internal(Option<InternalEvent>),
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
