//! What an assistant may have Zinc do with a paper besides reading its text: read it aloud to
//! the user.
//!
//! It is limited for each question of the user. The sidebar's controller says when a question
//! starts and ends, and takes from here what Zinc is to do on screen.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;

use crate::error::BrokerError;
use crate::host::{HostReadPort, PlaceRequest, SpeechPlace};
use crate::library_tools::{ChangeQueue, host_message, text_result};
use crate::scope::ResourceTarget;
use crate::token::SessionId;

/// What reading aloud would cost now, as the app knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadingVoice {
    /// The computer's own voices, or a server of the user's that asks for no key.
    Free,
    /// An online voice by this name, which may cost money.
    Paid(String),
    /// There is no voice to read with; why, in words for the assistant.
    Missing(String),
}

/// A paper to read aloud, as Zinc is to do it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaperReading {
    /// The PDF, and the paper it belongs to (the same for a PDF on its own).
    pub attachment_key: String,
    pub item_key: String,
    pub place: SpeechPlace,
}

#[derive(Debug, Default)]
struct Question {
    read_aloud: bool,
}

#[derive(Debug)]
struct Session {
    question: Question,
    /// The assistant is answering a message of the user.
    answering: bool,
    voice: ReadingVoice,
    /// The online voice the user allowed in this conversation.
    allowed_voice: Option<String>,
    readings: Vec<PaperReading>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            question: Question::default(),
            answering: false,
            voice: ReadingVoice::Missing("Zinc has no voice to read with.".to_owned()),
            allowed_voice: None,
            readings: Vec::new(),
        }
    }
}

/// Shared by the broker and the sidebar's controller.
#[derive(Debug, Default)]
pub struct PaperSessions {
    sessions: Mutex<HashMap<SessionId, Session>>,
}

impl PaperSessions {
    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, Session>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with<R>(&self, session: &SessionId, f: impl FnOnce(&mut Session) -> R) -> R {
        f(self.lock().entry(session.clone()).or_default())
    }

    /// The user sent a message: what may be done for one question starts afresh.
    pub fn begin_question(&self, session: &SessionId, voice: ReadingVoice) {
        self.with(session, |s| {
            s.question = Question::default();
            s.answering = true;
            s.voice = voice;
            s.readings.clear();
        });
    }

    /// The assistant has answered, or the user stopped it.
    pub fn end_question(&self, session: &SessionId) {
        self.with(session, |s| {
            s.answering = false;
            s.readings.clear();
        });
    }

    /// What Zinc was asked to read aloud since the last call.
    pub fn take_readings(&self, session: &SessionId) -> Vec<PaperReading> {
        self.with(session, |s| std::mem::take(&mut s.readings))
    }

    pub fn forget(&self, session: &SessionId) {
        self.lock().remove(session);
    }
}

/// What a call about a paper needs from the broker.
pub(crate) struct Looking {
    pub read_port: Arc<dyn HostReadPort>,
    pub changes: Arc<ChangeQueue>,
    pub papers: Arc<PaperSessions>,
    pub session: SessionId,
}

fn paper_keys(target: &ResourceTarget) -> (String, String) {
    let attachment = target.primary_key().to_owned();
    let item = match target {
        ResourceTarget::Attachment {
            parent_item_key: Some(parent),
            ..
        } => parent.as_str().to_owned(),
        _ => attachment.clone(),
    };
    (attachment, item)
}

impl Looking {
    fn title(&self, item: &str) -> String {
        self.read_port
            .names(vec![item.to_owned()])
            .ok()
            .and_then(|mut names| names.remove(item))
            .unwrap_or_else(|| item.to_owned())
    }

    /// `read_aloud`: queues the reading for the app, asking first for an online voice.
    pub(crate) fn read_aloud(
        &self,
        target: &ResourceTarget,
        at: &PlaceRequest,
        wait: std::time::Duration,
    ) -> Result<Value, BrokerError> {
        let (voice, ready) = self.papers.with(&self.session, |s| {
            let ready = if !s.answering {
                Err("Zinc reads aloud only while you answer a message of the user.")
            } else if s.question.read_aloud {
                Err("Zinc already started reading for this message. Do not start it again.")
            } else {
                Ok(s.allowed_voice.clone())
            };
            (s.voice.clone(), ready)
        });
        let allowed = match ready {
            Ok(allowed) => allowed,
            Err(why) => return Ok(text_result(why, true)),
        };
        if let ReadingVoice::Missing(why) = &voice {
            return Ok(text_result(why, true));
        }
        let place = match self.read_port.speech_place(target, at) {
            Ok(place) => place,
            Err(e) => return Ok(text_result(&host_message(&e), true)),
        };
        self.papers
            .with(&self.session, |s| s.question.read_aloud = true);
        let (attachment_key, item_key) = paper_keys(target);
        let title = self.title(&item_key);
        let said = format!(
            "Zinc is now reading \u{201c}{title}\u{201d} aloud to the user from {}. It highlights \
             what it reads, and the user can pause or stop it. Do not repeat the text yourself.",
            place.from
        );
        let from = place.from.clone();
        let reading = PaperReading {
            attachment_key,
            item_key,
            place,
        };
        let papers = Arc::clone(&self.papers);
        let session = self.session.clone();
        let start = move || {
            papers.with(&session, |s| {
                // Too late once the user has stopped the answer.
                if s.answering {
                    s.readings.push(reading);
                    text_result(&said, false)
                } else {
                    text_result("The user stopped this, so Zinc reads nothing.", true)
                }
            })
        };
        let name = match voice {
            ReadingVoice::Paid(name) if allowed.as_ref() != Some(&name) => name,
            _ => return Ok(start()),
        };
        let papers = Arc::clone(&self.papers);
        let session = self.session.clone();
        let voice_name = name.clone();
        let no = text_result(
            "The user did not allow the online voice, so Zinc reads nothing. Do not try again \
             unless the user asks.",
            true,
        );
        let refused = no.clone();
        let id = self.changes.ask(
            &self.session,
            "Read aloud with an online voice?".to_owned(),
            vec![
                ("Paper".to_owned(), title),
                ("From".to_owned(), from),
                ("Voice".to_owned(), name),
                (
                    "Cost".to_owned(),
                    "The text is sent to the voice's provider, which may charge for it.".to_owned(),
                ),
            ],
            Box::new(move |allow| {
                if !allow {
                    return refused;
                }
                papers.with(&session, |s| s.allowed_voice = Some(voice_name));
                start()
            }),
            no,
        )?;
        self.changes.result(&self.session, &id, wait)
    }
}
