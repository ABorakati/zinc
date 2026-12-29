//! Installs an assistant's add-on in the background and reports the state for the sidebar.
//!
//! The user sees the exact list of files first. [`AddonInstall::confirm`] installs that list and
//! does nothing in any other state.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use zn_chat_acp::{AcpCommandSpec, AcpError, check_starts};
use zn_chat_discovery::addon::{install, prepare};
use zn_chat_discovery::{AddonError, AddonHttp, AddonPlan, AddonRequest};
use zn_chat_ui::{AddonDownloadView, AddonSetupPhase, AddonSetupView};

const START_TIMEOUT: Duration = Duration::from_secs(30);

/// One install writes at a time: a cancelled one first finishes removing its files.
static WRITING: Mutex<()> = Mutex::new(());

enum Event {
    Planned(Box<AddonPlan>),
    Received(u64),
    Unpacked,
    Installed,
    Failed(AddonError),
}

/// Dropping it cancels the install, which then removes what it wrote.
pub(crate) struct AddonInstall {
    agent_id: String,
    phase: AddonSetupPhase,
    plan: Option<Box<AddonPlan>>,
    http: Arc<dyn AddonHttp>,
    cancel: Arc<AtomicBool>,
    events: mpsc::Receiver<Event>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    Unchanged,
    Changed,
    /// The add-on is ready for discovery.
    Installed,
    /// Cancelled in the background.
    Gone,
}

impl AddonInstall {
    /// Looks up what is needed. Downloads nothing.
    pub(crate) fn prepare(
        agent_id: String,
        request: AddonRequest,
        http: Arc<dyn AddonHttp>,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let events = in_background({
            let (http, cancel) = (Arc::clone(&http), Arc::clone(&cancel));
            move |_| {
                Ok(Event::Planned(Box::new(prepare(
                    &request, &*http, &cancel,
                )?)))
            }
        });
        Self {
            agent_id,
            phase: AddonSetupPhase::Checking,
            plan: None,
            http,
            cancel,
            events,
        }
    }

    /// The user agreed to the list in [`AddonSetupPhase::Consent`].
    pub(crate) fn confirm(&mut self, agent_id: &str, workspace: PathBuf) {
        if self.agent_id != agent_id || !matches!(self.phase, AddonSetupPhase::Consent { .. }) {
            return;
        }
        let Some(plan) = self.plan.take() else {
            return;
        };
        self.phase = AddonSetupPhase::Downloading {
            received_bytes: 0,
            total_bytes: plan.total_bytes(),
        };
        let (http, cancel) = (Arc::clone(&self.http), Arc::clone(&self.cancel));
        self.events = in_background(move |events| {
            let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
            install(&plan, &*http, &cancel, &mut |received| {
                let _ = events.send(Event::Received(received));
            })?;
            let _ = events.send(Event::Unpacked);
            let result = start_once(&plan, workspace, &cancel).and_then(|()| plan.finish());
            if result.is_err() {
                plan.discard();
            }
            result.map(|()| Event::Installed)
        });
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(
            self.phase,
            AddonSetupPhase::Checking
                | AddonSetupPhase::Downloading { .. }
                | AddonSetupPhase::Starting
        )
    }

    pub(crate) fn poll(&mut self) -> Progress {
        let mut progress = Progress::Unchanged;
        while let Ok(event) = self.events.try_recv() {
            progress = Progress::Changed;
            match event {
                Event::Planned(plan) => {
                    self.phase = consent(&plan);
                    self.plan = Some(plan);
                }
                Event::Received(bytes) => {
                    if let AddonSetupPhase::Downloading { received_bytes, .. } = &mut self.phase {
                        *received_bytes = bytes;
                    }
                }
                Event::Unpacked => self.phase = AddonSetupPhase::Starting,
                Event::Installed => return Progress::Installed,
                Event::Failed(AddonError::Cancelled) => return Progress::Gone,
                Event::Failed(AddonError::Failed(message)) => {
                    self.phase = AddonSetupPhase::Failed { message };
                }
            }
        }
        progress
    }

    pub(crate) fn agent_id(&self) -> &str {
        &self.agent_id
    }

    pub(crate) fn view(&self) -> AddonSetupView {
        AddonSetupView {
            agent_id: self.agent_id.clone(),
            phase: self.phase.clone(),
        }
    }
}

impl Drop for AddonInstall {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn in_background(
    work: impl FnOnce(&mpsc::Sender<Event>) -> Result<Event, AddonError> + Send + 'static,
) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel();
    let failed = tx.clone();
    let spawned = thread::Builder::new()
        .name("zn-chat-addon".to_owned())
        .spawn(move || {
            let last = work(&tx).unwrap_or_else(Event::Failed);
            let _ = tx.send(last);
        });
    if let Err(e) = spawned {
        let message = format!("Could not start the install: {e}");
        let _ = failed.send(Event::Failed(AddonError::Failed(message)));
    }
    rx
}

fn consent(plan: &AddonPlan) -> AddonSetupPhase {
    let mut files: Vec<_> = plan.files.iter().collect();
    // Largest first, so the main download is never below the fold.
    files.sort_by_key(|file| std::cmp::Reverse(file.bytes));
    AddonSetupPhase::Consent {
        items: files
            .into_iter()
            .map(|file| AddonDownloadView {
                name: file.name.clone(),
                version: file.version.clone(),
                host: file.url.split('/').nth(2).unwrap_or_default().to_owned(),
                bytes: file.bytes,
            })
            .collect(),
        total_bytes: plan.total_bytes(),
        folder: plan.dir.display().to_string(),
    }
}

/// Starts the add-on, waits for its first answer and stops it. Sends no question to the assistant.
fn start_once(plan: &AddonPlan, workspace: PathBuf, cancel: &AtomicBool) -> Result<(), AddonError> {
    let did_not_start = |reason: String| {
        AddonError::Failed(format!(
            "The add-on did not start, so Zinc removed it again. ({reason})"
        ))
    };
    std::fs::create_dir_all(&workspace).map_err(|e| did_not_start(e.to_string()))?;
    let command = plan.command().clone();
    let spec = AcpCommandSpec {
        executable: command.executable,
        argv: command.args,
        env_overrides: command.env,
        cwd: workspace,
    };
    check_starts(&spec, START_TIMEOUT, cancel).map_err(|e| match e {
        AcpError::Cancelled => AddonError::Cancelled,
        other => did_not_start(other.to_string()),
    })
}
