//! The model that looks at page pictures and rewrites answers for listening, when it is not the
//! chat's own: which one is chosen, the models each assistant offers, and the jobs given to it.
//!
//! Every job runs in a session of its own (`zn_chat_acp::helper`), with none of Zinc's tools.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use zn_chat_acp::helper::{self, Helper};
use zn_chat_acp::{AcpCommandSpec, ConfigOptionKindSummary, ConfigOptionSummary, PromptPart};
use zn_chat_broker::Describer;
use zn_chat_discovery::{AgentCommand, AgentId, without_own_zinc_servers};
use zn_chat_ui::{DynamicConfigChoiceView, DynamicConfigKindView, DynamicConfigOptionView};
use zn_i18n::{Arg, MsgId, t, tf};
use zn_ui_state::HelperModel;

/// The ids of the two menus in the chat's settings.
pub(crate) const ASSISTANT_MENU: &str = "zinc-helper-assistant";
pub(crate) const MODEL_MENU: &str = "zinc-helper-model";

/// How long a job may take, and how long listing an assistant's models may.
const JOB_TIMEOUT: Duration = Duration::from_secs(180);
const LIST_TIMEOUT: Duration = Duration::from_secs(60);

/// How to start an assistant for a job: as the chat starts it.
#[derive(Clone)]
pub(crate) struct Start {
    pub agent: Option<AgentId>,
    /// With the mark of AI Chat in its environment, so that the `zinc` command asks the user.
    pub command: AgentCommand,
    /// Addresses of Zinc's local server, which the assistant's own settings may name.
    pub zinc: Vec<String>,
    /// An empty folder of its own.
    pub dir: PathBuf,
    /// Options to choose, such as the model.
    pub settings: Vec<(String, String)>,
}

impl Start {
    /// The session to run, kept off the servers of Zinc the user added to the assistant. Can
    /// start another program, so not for the UI thread.
    pub(crate) fn helper(&self, timeout: Duration) -> Helper {
        let mut command = self.command.clone();
        let session_meta = without_own_zinc_servers(self.agent, &mut command, &self.zinc);
        Helper {
            command: AcpCommandSpec {
                executable: command.executable,
                argv: command.args,
                env_overrides: command.env,
                cwd: self.dir.clone(),
            },
            settings: self.settings.clone(),
            session_meta,
            timeout,
        }
    }

    pub(crate) fn in_folder(mut self, dir: std::path::PathBuf) -> Self {
        self.dir = dir;
        self
    }

    /// The chats the assistant kept in the folder, after deleting one. Blocks.
    pub(crate) fn kept_chats(
        &self,
        delete: Option<String>,
    ) -> Result<Option<helper::KeptChats>, helper::HelperError> {
        helper::kept_chats(&self.helper(LIST_TIMEOUT), delete)
    }
}

/// What an assistant offers as models.
#[derive(Debug, Clone)]
pub(crate) enum Models {
    Loading,
    Listed {
        option: String,
        choices: Vec<(String, String)>,
    },
    Failed(helper::HelperError),
}

/// Text rewritten for listening, or why there is none.
pub(crate) struct Explanation {
    pub message_id: String,
    pub result: Result<String, String>,
}

pub(crate) struct Helpers {
    /// `None`: the chat's own model, and pictures go into the chat.
    pub chosen: Option<HelperModel>,
    pub models: BTreeMap<String, Models>,
    listed: (Sender<(String, Models)>, Receiver<(String, Models)>),
    explained: (Sender<Explanation>, Receiver<Explanation>),
    /// Ends the jobs of the current question.
    stop: Arc<AtomicBool>,
    /// Ends the rewriting of an answer.
    explain_stop: Arc<AtomicBool>,
}

impl Default for Helpers {
    fn default() -> Self {
        Self {
            chosen: None,
            models: BTreeMap::new(),
            listed: channel(),
            explained: channel(),
            stop: Arc::default(),
            explain_stop: Arc::default(),
        }
    }
}

impl Drop for Helpers {
    fn drop(&mut self) {
        self.stop_jobs();
        self.stop_explaining();
    }
}

impl Helpers {
    /// The user stopped, started over or left.
    pub(crate) fn stop_jobs(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
    }

    pub(crate) fn stop_explaining(&mut self) {
        self.explain_stop.store(true, Ordering::Relaxed);
        self.explain_stop = Arc::default();
    }

    /// Takes in what the threads found. `true` when something changed.
    pub(crate) fn poll(&mut self) -> (bool, Vec<Explanation>) {
        let mut changed = false;
        while let Ok((agent, models)) = self.listed.1.try_recv() {
            self.models.insert(agent, models);
            changed = true;
        }
        (changed, self.explained.1.try_iter().collect())
    }

    /// Asks `agent` for its models, unless known or being asked.
    pub(crate) fn list_models(&mut self, agent: &str, start: Start) {
        if matches!(
            self.models.get(agent),
            Some(Models::Loading | Models::Listed { .. })
        ) {
            return;
        }
        self.models.insert(agent.to_owned(), Models::Loading);
        let (tx, agent) = (self.listed.0.clone(), agent.to_owned());
        std::thread::spawn(move || {
            let helper = start.helper(LIST_TIMEOUT);
            let models = match helper::options(&helper, &AtomicBool::new(false)) {
                Ok(options) => models_of(&options),
                Err(e) => Models::Failed(e),
            };
            let _ = tx.send((agent, models));
        });
    }

    /// Rewrites an answer for listening; the result arrives with [`Self::poll`].
    pub(crate) fn explain(&mut self, message_id: String, answer: &str, start: Start) {
        self.stop_explaining();
        let (tx, stop) = (self.explained.0.clone(), Arc::clone(&self.explain_stop));
        let prompt = format!(
            "Rewrite the answer below so that it can be listened to. Say its tables, formulas and \
             code in plain sentences that explain them, with their values. Keep the rest as it \
             is, in the same language. Reply with the rewritten text only, in plain paragraphs \
             without Markdown, formulas or lists. Do not use tools.\n\n<answer>\n{answer}\n</answer>"
        );
        std::thread::spawn(move || {
            let helper = start.helper(JOB_TIMEOUT);
            let result = helper::ask(&helper, vec![PromptPart::Text(prompt)], &stop)
                .map_err(|e| helper_error(&e));
            if !stop.load(Ordering::Relaxed) {
                let _ = tx.send(Explanation { message_id, result });
            }
        });
    }

    /// Turns page pictures into words with `helper`, for the broker to call on its own thread.
    pub(crate) fn describer(&self, start: Start) -> Describer {
        let stop = Arc::clone(&self.stop);
        Arc::new(move |pictures: Vec<String>| {
            let mut parts = vec![PromptPart::Text(
                "The attached images are pages of a paper, in order. For each one, say what it \
                 shows: its headings and text, and every figure (shapes, colours, labels), table \
                 and formula with its values. Reply with that only. Do not use tools."
                    .to_owned(),
            )];
            parts.extend(pictures.into_iter().map(|data_base64| PromptPart::Image {
                mime_type: "image/png".to_owned(),
                data_base64,
            }));
            match helper::ask(&start.helper(JOB_TIMEOUT), parts, &stop) {
                Ok(text) => Ok(text),
                Err(helper::HelperError::NoPictures) => Err(
                    "The assistant chosen for pictures cannot see them. Tell the user to choose \
                     another in the chat settings."
                        .to_owned(),
                ),
                Err(e) => Err(format!("The model chosen for pictures failed. {e}")),
            }
        })
    }

    /// The two menus of the chat's settings, with `assistants` as `(id, name)`.
    pub(crate) fn menus(&self, assistants: &[(String, String)]) -> Vec<DynamicConfigOptionView> {
        let choice = |value: &str, label: &str| DynamicConfigChoiceView {
            value: value.to_owned(),
            label: label.to_owned(),
            description: None,
            group: None,
        };
        let menu = |id: &str, name: &str, current: &str, choices| DynamicConfigOptionView {
            id: id.to_owned(),
            name: name.to_owned(),
            description: None,
            category: None,
            kind: DynamicConfigKindView::Select {
                current_value: current.to_owned(),
                choices,
            },
        };
        let chosen_agent = self.chosen.as_ref().map_or("", |c| c.agent.as_str());
        let mut offered = vec![choice("", &t(MsgId::AppChatHelperOwn))];
        offered.extend(assistants.iter().map(|(id, name)| choice(id, name)));
        let mut menus = vec![menu(
            ASSISTANT_MENU,
            &t(MsgId::AppChatHelperAssistant),
            chosen_agent,
            offered,
        )];
        let Some(chosen) = &self.chosen else {
            return menus;
        };
        let mut models = vec![choice("", &t(MsgId::AppChatHelperDefaultModel))];
        let mut note = None;
        match self.models.get(&chosen.agent) {
            Some(Models::Listed { choices, .. }) => {
                models.extend(choices.iter().map(|(value, name)| choice(value, name)));
            }
            Some(Models::Loading) => note = Some(t(MsgId::AppChatHelperListing).to_string()),
            Some(Models::Failed(why)) => note = Some(helper_error(why)),
            None => {}
        }
        // The chosen one shows its name also before the list is there.
        if !chosen.value.is_empty() && !models.iter().any(|m| m.value == chosen.value) {
            models.push(choice(&chosen.value, &chosen.value));
        }
        let mut model = menu(MODEL_MENU, &t(MsgId::ChatModelLabel), &chosen.value, models);
        model.description = note;
        menus.push(model);
        menus
    }

    /// The user's choice in one of the two menus.
    pub(crate) fn choose(&mut self, menu: &str, value: &str) {
        if menu == ASSISTANT_MENU {
            self.chosen = (!value.is_empty()).then(|| HelperModel {
                agent: value.to_owned(),
                option: String::new(),
                value: String::new(),
            });
        } else if let Some(chosen) = &mut self.chosen {
            chosen.value = value.to_owned();
            chosen.option = match self.models.get(&chosen.agent) {
                Some(Models::Listed { option, .. }) if !value.is_empty() => option.clone(),
                _ => String::new(),
            };
        }
    }
}

/// Why a job did not work, for the user.
fn helper_error(error: &helper::HelperError) -> String {
    use helper::HelperError as E;
    let id = match error {
        E::NotSignedIn => MsgId::AppChatHelperNotSignedIn,
        E::NoPictures => MsgId::AppChatHelperNoPictures,
        E::TimedOut => MsgId::AppChatHelperTimedOut,
        // Only after the user stopped it, and then nothing is shown.
        E::Stopped => return String::new(),
        E::Failed(why) => return tf(MsgId::AppChatHelperFailed, &[("error", Arg::Text(why))]),
    };
    t(id).to_string()
}

/// The model menu among the options an assistant offers.
fn models_of(options: &[ConfigOptionSummary]) -> Models {
    options
        .iter()
        .filter(|o| o.category.as_deref() == Some("model"))
        .find_map(|o| match &o.kind {
            ConfigOptionKindSummary::Select { options, .. } => Some(Models::Listed {
                option: o.id.clone(),
                choices: options
                    .iter()
                    .map(|c| (c.value.clone(), c.name.clone()))
                    .collect(),
            }),
            _ => None,
        })
        .unwrap_or(Models::Listed {
            option: String::new(),
            choices: Vec::new(),
        })
}

/// The job settings for a chosen model.
pub(crate) fn settings_of(option: &str, value: &str) -> Vec<(String, String)> {
    if option.is_empty() || value.is_empty() {
        Vec::new()
    } else {
        vec![(option.to_owned(), value.to_owned())]
    }
}
