//! Adding, removing and signing in to assistants.
//!
//! Zinc asks the public list of assistants only when the user opens the "Add assistant" page. It
//! never sees or keeps a password or token: signing in happens in the assistant's own program.

use std::sync::{Arc, mpsc};
use std::thread;

use zn_chat_acp::{AuthMethodSummary, SessionWorkerHandle};
use zn_chat_discovery::{CatalogEntry, CatalogState, KNOWN_AGENTS, NpmHttp, catalog};
use zn_chat_ui::{
    AddonSetupPhase, AgentAuthStatus, AgentConnectionState, CatalogEntryState, CatalogEntryView,
    CatalogView, SignInMethodView, SignInView,
};

use super::ChatController;
use crate::chat_addon::{AddonInstall, CatalogLoad, CatalogLoadProgress};

/// The "Add assistant" page while it is open.
#[derive(Default)]
pub(super) struct Catalog {
    load: Option<CatalogLoad>,
    entries: Vec<CatalogEntry>,
    failed: Option<String>,
}

/// The result of removing an added assistant: its id, and what went wrong.
pub(super) type Removal = mpsc::Receiver<(String, Result<(), String>)>;

impl ChatController {
    fn addon_http(&mut self) -> Arc<dyn zn_chat_discovery::AddonHttp> {
        Arc::clone(
            self.addon_http
                .get_or_insert_with(|| Arc::new(NpmHttp::new())),
        )
    }

    pub(super) fn open_catalog(&mut self) {
        if !self.enabled {
            return;
        }
        let (path, pathext) = self.path_env();
        let load = CatalogLoad::start(self.addon_http(), self.addons_dir.clone(), path, pathext);
        self.catalog = Some(Catalog {
            load: Some(load),
            ..Catalog::default()
        });
        self.dirty = true;
    }

    pub(super) fn poll_catalog(&mut self) {
        let Some(page) = self.catalog.as_mut() else {
            return;
        };
        let Some(load) = page.load.as_mut() else {
            return;
        };
        match load.poll() {
            CatalogLoadProgress::Unchanged => return,
            CatalogLoadProgress::Ready(entries) => page.entries = entries,
            CatalogLoadProgress::Failed(message) => page.failed = Some(message),
        }
        page.load = None;
        self.dirty = true;
    }

    pub(super) fn catalog_view(&self) -> Option<CatalogView> {
        let page = self.catalog.as_ref()?;
        if page.load.is_some() {
            return Some(CatalogView::Loading);
        }
        if let Some(message) = &page.failed {
            return Some(CatalogView::Failed {
                message: message.clone(),
            });
        }
        let entries = page
            .entries
            .iter()
            .map(|e| CatalogEntryView {
                id: e.id.clone(),
                name: e.name.clone(),
                description: e.description.clone(),
                publisher: e.publisher.clone(),
                state: match &e.state {
                    CatalogState::Found => CatalogEntryState::Found,
                    CatalogState::Available => CatalogEntryState::Available,
                    CatalogState::Added => CatalogEntryState::Added,
                    CatalogState::Unavailable { reason } => CatalogEntryState::Unavailable {
                        reason: reason.clone(),
                    },
                },
            })
            .collect();
        Some(CatalogView::Ready { entries })
    }

    pub(super) fn add_from_catalog(&mut self, id: &str) {
        let running = self.addon_install.as_ref().is_some_and(|i| i.is_running());
        if !self.enabled || running {
            return;
        }
        let Some(entry) = self.catalog.as_ref().and_then(|page| {
            page.entries.iter().find(|e| {
                e.id == id && matches!(e.state, CatalogState::Found | CatalogState::Available)
            })
        }) else {
            return;
        };
        let entry = entry.clone();
        let (path, pathext) = self.path_env();
        let http = self.addon_http();
        self.adding = Some(entry.id.clone());
        self.addon_install = Some(AddonInstall::prepare_catalog(
            entry,
            self.addons_dir.clone(),
            path,
            pathext,
            http,
        ));
        self.dirty = true;
    }

    /// An assistant that is on the computer already has nothing to agree to download.
    pub(super) fn confirm_if_nothing_to_download(&mut self) {
        let Some(install) = self.addon_install.as_mut() else {
            return;
        };
        if self.adding.as_deref() != Some(install.agent_id()) {
            return;
        }
        if matches!(&install.view().phase, AddonSetupPhase::Consent { items, .. } if items.is_empty())
        {
            let id = install.agent_id().to_owned();
            install.confirm(&id, self.workspace_dir.clone());
        }
    }

    fn set_catalog_state(&mut self, id: &str, state: CatalogState) {
        if let Some(entry) = self
            .catalog
            .as_mut()
            .and_then(|page| page.entries.iter_mut().find(|e| e.id == id))
        {
            entry.state = state;
        }
    }

    pub(super) fn added_from_catalog(&mut self, id: &str) {
        if self.adding.as_deref() == Some(id) {
            self.adding = None;
            self.set_catalog_state(id, CatalogState::Added);
        }
    }

    pub(super) fn remove_agent(&mut self, id: String) {
        let built_in = KNOWN_AGENTS
            .iter()
            .any(|a| a.registry_id == id && !a.in_catalog);
        if !self.enabled || built_in || self.removal.is_some() || !catalog::is_valid_id(&id) {
            return;
        }
        // The files of a running program cannot be deleted on every system: wait for it to end.
        let worker: Option<SessionWorkerHandle> =
            if self.selected_agent_id.as_deref() == Some(id.as_str()) {
                let worker = self.worker.take();
                if let Some(worker) = &worker {
                    let _ = worker.shutdown();
                }
                self.disconnect_agent_only("assistant removed");
                worker
            } else {
                None
            };
        let root = self.addons_dir.clone();
        let (tx, rx) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("zn-chat-remove".to_owned())
            .spawn(move || {
                if let Some(worker) = worker {
                    let _ = worker.join();
                }
                let result = catalog::remove(&root, &id).map_err(|e| e.to_string());
                let _ = tx.send((id, result));
            });
        match spawned {
            Ok(_) => self.removal = Some(rx),
            Err(e) => {
                let err_s = e.to_string();
                self.status_banner = Some(
                    zn_ui_theme::tr_args(
                        zn_i18n::MsgId::AppChatRemoveAssistantFailed,
                        &[("err", err_s.as_str())],
                    )
                    .to_string(),
                );
            }
        }
        self.dirty = true;
    }

    pub(super) fn poll_removal(&mut self) {
        let Some((id, result)) = self.removal.as_ref().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        self.removal = None;
        match result {
            Ok(()) => {
                self.set_catalog_state(&id, CatalogState::Available);
                self.acknowledged_agents.remove(&id);
                self.chosen_options.remove(&id);
                if self.selected_agent_id.as_deref() == Some(id.as_str()) {
                    self.selected_agent_id = None;
                    self.sync_trust_for_selected_agent();
                }
                self.persist_prefs();
                self.refresh_agents();
            }
            Err(message) => {
                self.status_banner = Some(
                    zn_ui_theme::tr_args(
                        zn_i18n::MsgId::AppChatRemoveAssistantFailed,
                        &[("err", message.as_str())],
                    )
                    .to_string(),
                );
            }
        }
        self.dirty = true;
    }

    pub(super) fn sign_in_required(&mut self, message: String, methods: Vec<AuthMethodSummary>) {
        // Signing in takes as long as the user takes.
        self.connect_started_at = None;
        let selected = self.selected_agent_id.clone();
        let mut agent_name = zn_ui_theme::tr(zn_i18n::MsgId::ChatQuestionAskerDefault).to_string();
        if let Some(desc) = self
            .agents
            .iter_mut()
            .find(|a| Some(&a.id) == selected.as_ref())
        {
            agent_name.clone_from(&desc.display_name);
            desc.auth_status = AgentAuthStatus::SignInRequired {
                hint: message.clone(),
            };
        }
        // Nothing to press: the user sets something up outside Zinc and starts again.
        if methods.is_empty() {
            self.finish_active_turn_error(message.clone());
            self.disconnect_agent_only("sign-in needed outside Zinc");
            self.connection = AgentConnectionState::Error { message };
            return;
        }
        self.sign_in = Some(SignInView {
            agent_name,
            methods: methods
                .into_iter()
                .map(|m| SignInMethodView {
                    id: m.id,
                    name: m.name,
                    description: m.description,
                })
                .collect(),
            waiting: false,
            error: None,
        });
        self.dirty = true;
    }

    pub(super) fn sign_in_with(&mut self, method_id: &str) {
        let (Some(sign_in), Some(worker)) = (self.sign_in.as_mut(), self.worker.as_ref()) else {
            return;
        };
        if sign_in.waiting || !sign_in.methods.iter().any(|m| m.id == method_id) {
            return;
        }
        match worker.authenticate(method_id) {
            Ok(()) => {
                sign_in.waiting = true;
                sign_in.error = None;
            }
            Err(e) => {
                let err_s = e.to_string();
                sign_in.error = Some(
                    zn_ui_theme::tr_args(
                        zn_i18n::MsgId::AppChatSignInStartFailed,
                        &[("err", err_s.as_str())],
                    )
                    .to_string(),
                );
            }
        }
        self.dirty = true;
    }
}
