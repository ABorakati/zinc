//! A session of its own for one small job, such as describing pictures: it gets none of the
//! host's tools, has every permission request refused, answers once and ends.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use agent_client_protocol::{ByteStreams, Client};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::executor::block_on;

use crate::client::AcpClient;
use crate::error::AcpError;
use crate::runner::AcpProcess;
use crate::{
    AcpCommandSpec, ClientConfig, ConfigOptionKindSummary, ConfigOptionSummary, PermissionPolicy,
    PromptPart, SessionConfigValue, SessionEvent, SessionLaunchConfig, SessionWorkerHandle,
    StoredSession, spawn_session_worker,
};

const POLL_EVERY: Duration = Duration::from_millis(20);
/// The most text an answer may have.
const MAX_ANSWER_BYTES: usize = 200_000;
/// Modes that let an assistant do the least, the most careful first.
const CAREFUL_MODES: &[&str] = &["read-only", "default", "ask", "plan"];

/// Which assistant does the job.
#[derive(Debug, Clone)]
pub struct Helper {
    pub command: AcpCommandSpec,
    /// Options to choose before asking, such as the model: option id and value.
    pub settings: Vec<(String, String)>,
    /// [`ClientConfig::session_meta`].
    pub session_meta: Option<serde_json::Map<String, serde_json::Value>>,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HelperError {
    #[error("The assistant is not signed in.")]
    NotSignedIn,
    #[error("The assistant cannot be given pictures.")]
    NoPictures,
    #[error("Stopped.")]
    Stopped,
    #[error("The assistant did not answer in time.")]
    TimedOut,
    #[error("The assistant could not do it: {0}")]
    Failed(String),
}

/// Ends the worker when the job is over, however it went.
struct Session(Option<SessionWorkerHandle>);

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            let _ = handle.shutdown();
            let _ = handle.join();
        }
    }
}

/// The options the assistant offers, such as its models. Asks it nothing.
pub fn options(helper: &Helper, stop: &AtomicBool) -> Result<Vec<ConfigOptionSummary>, HelperError> {
    run(helper, None, stop).map(|(options, _)| options)
}

/// Sends `parts` and returns the text of the answer. Blocks: call it off the UI thread.
pub fn ask(helper: &Helper, parts: Vec<PromptPart>, stop: &AtomicBool) -> Result<String, HelperError> {
    run(helper, Some(parts), stop).map(|(_, answer)| answer)
}

/// The chats an assistant kept in the folder it is started in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptChats {
    pub chats: Vec<StoredSession>,
    pub can_delete: bool,
}

/// Starts the assistant only to ask for its chats, without a conversation; first deletes the chat
/// `delete`. `None` when it cannot list its chats and open them again. Blocks: call it off the UI
/// thread.
pub fn kept_chats(helper: &Helper, delete: Option<String>) -> Result<Option<KeptChats>, HelperError> {
    let failed = |e: AcpError| HelperError::Failed(e.to_string());
    let (process, stdout, stdin) = AcpProcess::spawn(&helper.command).map_err(failed)?;
    let cwd = helper.command.cwd.clone();
    let mut found = None;
    let visit = async {
        let _ = Client
            .v1()
            .name("zinc")
            .connect_with(ByteStreams::new(stdin, stdout), async |cx| {
                let list = async {
                    let client =
                        AcpClient::init_on_with_auth_terminal(cx, ClientConfig::default(), true).await?;
                    let caps = client.capabilities().clone();
                    if !(caps.load_session && caps.session_capabilities.list) {
                        return Ok(None);
                    }
                    if let Some(id) = delete {
                        AcpClient::delete_session(client.connection().clone(), id).await?;
                    }
                    let chats = AcpClient::list_sessions(client.connection().clone(), cwd).await?;
                    Ok(Some(KeptChats { chats, can_delete: caps.session_capabilities.delete }))
                };
                found = Some(list.await);
                Ok(())
            })
            .await;
    };
    // Dropped at the end, which wakes the timer early.
    let (_over, over) = mpsc::channel::<()>();
    let (ring, rung) = oneshot::channel::<()>();
    let timeout = helper.timeout;
    thread::spawn(move || {
        if over.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
            let _ = ring.send(());
        }
    });
    let in_time = block_on(async {
        let mut visit = std::pin::pin!(visit.fuse());
        // Waits for the ring alone: a timer that ended early does not count as one.
        let mut alarm = std::pin::pin!(rung.fuse());
        futures::select! {
            _ = visit => true,
            _ = alarm => false,
        }
    });
    process.shutdown(Duration::from_secs(2));
    match found {
        Some(listed) => listed.map_err(failed),
        None if in_time => Err(HelperError::Failed("it ended early.".to_owned())),
        None => Err(HelperError::TimedOut),
    }
}

/// The careful mode to choose among the offered ones, unless one is chosen already.
fn careful_mode(options: &[ConfigOptionSummary]) -> Option<(String, String)> {
    let mode = options
        .iter()
        .find(|o| o.category.as_deref() == Some("mode"))?;
    let ConfigOptionKindSummary::Select {
        current_value,
        options,
    } = &mode.kind
    else {
        return None;
    };
    let careful = CAREFUL_MODES
        .iter()
        .find(|m| options.iter().any(|o| o.value == **m))?;
    (current_value != careful).then(|| (mode.id.clone(), (*careful).to_owned()))
}

fn run(
    helper: &Helper,
    parts: Option<Vec<PromptPart>>,
    stop: &AtomicBool,
) -> Result<(Vec<ConfigOptionSummary>, String), HelperError> {
    let failed = |e: &dyn std::fmt::Display| HelperError::Failed(e.to_string());
    let pictures = parts
        .iter()
        .flatten()
        .any(|p| matches!(p, PromptPart::Image { .. }));
    let launch = SessionLaunchConfig {
        command: helper.command.clone(),
        client: ClientConfig {
            permission_policy: PermissionPolicy::DenyAll,
            session_meta: helper.session_meta.clone(),
            ..ClientConfig::default()
        },
        mcp_servers: Vec::new(),
        restore: None,
    };
    let mut session = Session(Some(spawn_session_worker(launch).map_err(|e| failed(&e))?));
    let handle = session.0.as_mut().expect("just made");
    let deadline = Instant::now() + helper.timeout;

    let mut offered = Vec::new();
    // Settings asked for and not yet confirmed.
    let mut unconfirmed = 0usize;
    let mut parts = parts;
    let mut answer = String::new();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(HelperError::Stopped);
        }
        if Instant::now() > deadline {
            return Err(HelperError::TimedOut);
        }
        let Some(event) = handle.try_recv_event() else {
            thread::sleep(POLL_EVERY);
            continue;
        };
        match event {
            SessionEvent::Initialized { capabilities, .. } => {
                if pictures && !capabilities.prompt_capabilities.image {
                    return Err(HelperError::NoPictures);
                }
            }
            SessionEvent::SessionReady { config_options, .. } => {
                offered = config_options;
                if parts.is_none() {
                    return Ok((offered, answer));
                }
                let settings = helper
                    .settings
                    .iter()
                    .cloned()
                    .chain(careful_mode(&offered));
                for (id, value) in settings {
                    handle
                        .set_config_option(id, SessionConfigValue::ValueId(value))
                        .map_err(|e| failed(&e))?;
                    unconfirmed += 1;
                }
                if unconfirmed == 0
                    && let Some(parts) = parts.take()
                {
                    handle.prompt_parts(parts).map_err(|e| failed(&e))?;
                }
            }
            SessionEvent::SettingChanged { .. } => {
                unconfirmed = unconfirmed.saturating_sub(1);
                if unconfirmed == 0
                    && let Some(parts) = parts.take()
                {
                    handle.prompt_parts(parts).map_err(|e| failed(&e))?;
                }
            }
            SessionEvent::MessageChunk(chunk) if parts.is_none() => {
                if answer.len() + chunk.len() <= MAX_ANSWER_BYTES {
                    answer.push_str(&chunk);
                }
            }
            SessionEvent::PromptComplete { .. } if parts.is_none() => {
                return Ok((offered, answer));
            }
            SessionEvent::AuthRequired { .. } => return Err(HelperError::NotSignedIn),
            SessionEvent::PromptError { message, .. }
            | SessionEvent::ControlError { message, .. } => {
                return Err(HelperError::Failed(message));
            }
            SessionEvent::Closed(report) => {
                return Err(HelperError::Failed(
                    report.error.unwrap_or_else(|| "it ended early.".to_owned()),
                ));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConfigChoiceSummary;

    #[test]
    fn the_most_careful_mode_offered_is_chosen() {
        let mode = |current: &str, offered: &[&str]| {
            careful_mode(&[ConfigOptionSummary {
                id: "mode".to_owned(),
                name: "Mode".to_owned(),
                description: None,
                category: Some("mode".to_owned()),
                kind: ConfigOptionKindSummary::Select {
                    current_value: current.to_owned(),
                    options: offered
                        .iter()
                        .map(|v| ConfigChoiceSummary {
                            value: (*v).to_owned(),
                            name: (*v).to_owned(),
                            description: None,
                            group: None,
                        })
                        .collect(),
                },
            }])
            .map(|(_, value)| value)
        };
        assert_eq!(
            mode("auto", &["auto", "plan", "default"]).as_deref(),
            Some("default")
        );
        assert_eq!(
            mode("full-access", &["auto", "read-only", "full-access"]).as_deref(),
            Some("read-only")
        );
        assert_eq!(mode("default", &["default", "bypassPermissions"]), None);
        assert_eq!(mode("yolo", &["yolo"]), None);
    }
}
