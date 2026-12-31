//! What an assistant may have Zinc do with a paper besides reading its text: show it pages as
//! pictures, and read it aloud to the user.
//!
//! Both are limited for each question of the user. The sidebar's controller says when a question
//! starts and ends, and takes from here what Zinc is to do on screen.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};

use crate::error::BrokerError;
use crate::host::{HostError, HostReadPort, PlaceRequest, SpeechPlace};
use crate::library_tools::{ChangeQueue, host_message, text_result};
use crate::sanitize::untrusted_meta;
use crate::scope::{LibraryId, ResourceTarget};
use crate::token::SessionId;

/// Pages one call returns at most.
pub const PAGES_PER_CALL: u32 = 5;
/// Looking at more pages of one paper for one question asks the user first.
pub const ASK_ABOVE_PAGES: u32 = 15;
/// And asks once more when this many have been looked at.
pub const ASK_AGAIN_AT_PAGES: u32 = 60;
/// What a page costs, roughly: an A4 page 1000 pixels wide.
pub const TOKENS_PER_PAGE: u64 = 1_800;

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

/// The pages of one paper an assistant was shown for the current question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Looked {
    pub title: String,
    /// 0 when not known.
    pub total: u32,
    /// Every page shown, one shown twice counted twice.
    pub pages: Vec<u32>,
    /// Pages whose pictures are being made. They count as shown until that fails.
    coming: u32,
    /// Ranges the user allowed, each up to a number of pages shown.
    allowed: Vec<(u32, u32, u32)>,
    refused: Vec<(u32, u32)>,
}

#[derive(Debug, Default)]
struct Question {
    /// Which question of the conversation this is, so that late work does not count for another.
    number: u64,
    read_aloud: bool,
    looked: BTreeMap<String, Looked>,
}

/// Turns page pictures (base64 PNG) into a description, with a model the user chose for it.
/// Blocks for as long as that takes.
pub type Describer = Arc<dyn Fn(Vec<String>) -> Result<String, String> + Send + Sync>;

struct Session {
    question: Question,
    /// The assistant is answering a message of the user.
    answering: bool,
    voice: ReadingVoice,
    /// The online voice the user allowed in this conversation.
    allowed_voice: Option<String>,
    pictures: bool,
    /// Who looks at page pictures instead of the assistant, by name.
    looker: Option<(String, Describer)>,
    /// Tokens the assistant still has room for, when it says.
    room: Option<u64>,
    readings: Vec<PaperReading>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            question: Question::default(),
            answering: false,
            voice: ReadingVoice::Missing("Zinc has no voice to read with.".to_owned()),
            allowed_voice: None,
            pictures: true,
            looker: None,
            room: None,
            readings: Vec::new(),
        }
    }
}

#[derive(Default)]
struct State {
    sessions: HashMap<SessionId, Session>,
    /// Bumped when what was looked at changes.
    version: u64,
}

/// Shared by the broker and the sidebar's controller.
#[derive(Default)]
pub struct PaperSessions {
    state: Mutex<State>,
}

impl std::fmt::Debug for PaperSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaperSessions").finish_non_exhaustive()
    }
}

impl PaperSessions {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with<R>(&self, session: &SessionId, f: impl FnOnce(&mut Session) -> R) -> R {
        f(self.lock().sessions.entry(session.clone()).or_default())
    }

    /// The user sent a message: what may be done for one question starts afresh.
    pub fn begin_question(&self, session: &SessionId, voice: ReadingVoice) {
        self.with(session, |s| {
            s.question = Question {
                number: s.question.number + 1,
                ..Question::default()
            };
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

    /// Whether the assistant says it takes pictures.
    pub fn set_pictures(&self, session: &SessionId, pictures: bool) {
        self.with(session, |s| s.pictures = pictures);
    }

    pub(crate) fn pictures(&self, session: &SessionId) -> bool {
        self.with(session, |s| s.pictures)
    }

    /// Has `describer`, called `name`, look at page pictures for this conversation, so that
    /// the assistant gets its words instead of them.
    pub fn set_looker(&self, session: &SessionId, looker: Option<(String, Describer)>) {
        self.with(session, |s| s.looker = looker);
    }

    /// How many tokens the assistant has room for, when it says.
    pub fn set_room(&self, session: &SessionId, room: Option<u64>) {
        self.with(session, |s| s.room = room);
    }

    /// What Zinc was asked to read aloud since the last call.
    pub fn take_readings(&self, session: &SessionId) -> Vec<PaperReading> {
        self.with(session, |s| std::mem::take(&mut s.readings))
    }

    /// Changes whenever [`Self::looked`] does.
    pub fn version(&self) -> u64 {
        self.lock().version
    }

    /// The pages shown for the current question, by attachment key.
    pub fn looked(&self, session: &SessionId) -> Vec<(String, Looked)> {
        self.with(session, |s| {
            s.question
                .looked
                .iter()
                .filter(|(_, l)| !l.pages.is_empty())
                .map(|(k, l)| (k.clone(), l.clone()))
                .collect()
        })
    }

    pub fn forget(&self, session: &SessionId) {
        self.lock().sessions.remove(session);
    }
}

/// What showing `batch` of the range `first..=last` needs.
#[derive(Debug, PartialEq, Eq)]
enum Gate {
    Show,
    /// Ask, and if allowed cover the range up to this many pages shown.
    Ask { ceiling: u32 },
    Refused,
}

impl Looked {
    /// Pages shown, and on their way.
    fn shown(&self) -> u32 {
        self.pages.len() as u32 + self.coming
    }
}

fn gate(looked: &Looked, first: u32, last: u32, batch: u32) -> Gate {
    let shown = looked.shown();
    let after = shown + batch;
    let within = |a: u32, b: u32| first >= a && first + batch - 1 <= b;
    if looked
        .allowed
        .iter()
        .any(|&(a, b, ceiling)| within(a, b) && after <= ceiling)
    {
        return Gate::Show;
    }
    if looked.refused.iter().any(|&(a, b)| within(a, b)) && after > ASK_ABOVE_PAGES {
        return Gate::Refused;
    }
    if shown + (last - first + 1) <= ASK_ABOVE_PAGES {
        return Gate::Show;
    }
    let ceiling = if after <= ASK_AGAIN_AT_PAGES {
        ASK_AGAIN_AT_PAGES
    } else {
        u32::MAX
    };
    Gate::Ask { ceiling }
}

/// What a call about a paper's pages needs from the broker.
pub(crate) struct Looking {
    pub read_port: Arc<dyn HostReadPort>,
    pub changes: Arc<ChangeQueue>,
    pub papers: Arc<PaperSessions>,
    pub session: SessionId,
    pub library_id: LibraryId,
}

/// The pictures to show once allowed, and how to get them.
pub(crate) type Pictures = Box<dyn FnOnce() -> Result<Value, BrokerError> + Send>;

/// Says after an answer of the MCP server's reading tools that pages without text can be looked
/// at, so that nothing is guessed about a scan.
pub(crate) fn note_missing_text(tool: &str, result: &mut Value) {
    let missing = match tool {
        "get_fulltext" => result["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("No full text is indexed")),
        "pdf_inspect" => result["structuredContent"]["pages"]
            .as_array()
            .is_some_and(|pages| {
                pages
                    .iter()
                    .any(|p| p["text"].as_str().is_some_and(|t| t.trim().is_empty()))
            }),
        _ => false,
    };
    if missing && let Some(content) = result["content"].as_array_mut() {
        content.push(json!({
            "type": "text",
            "text": "There are pages without text here, such as a scan. Look at them with \
                look_at_pages instead of guessing what they say.",
        }));
    }
}

const NO_PICTURES: &str = "This assistant cannot be given pictures, so Zinc shows it no pages. \
    Use the text tools, and tell the user when a page has no text to read.";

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

fn pages_text(n: u32) -> String {
    match n {
        1 => "1 page".to_owned(),
        n => format!("{n} pages"),
    }
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Looking {
    fn title(&self, item: &str) -> String {
        self.read_port
            .names(vec![item.to_owned()])
            .ok()
            .and_then(|mut names| names.remove(item))
            .unwrap_or_else(|| item.to_owned())
    }

    /// Shows the pages `first..first+batch` of the range `first..=last` with `pictures`, after
    /// asking the user when the rules say so. Counts them as shown.
    pub(crate) fn show(
        &self,
        target: &ResourceTarget,
        first: u32,
        last: u32,
        batch: u32,
        total: u32,
        wait: std::time::Duration,
        pictures: Pictures,
    ) -> Result<Value, BrokerError> {
        let looker = self.papers.with(&self.session, |s| s.looker.clone());
        if looker.is_none() && !self.papers.pictures(&self.session) {
            return Ok(text_result(NO_PICTURES, true));
        }
        let by = looker.as_ref().map(|(name, _)| name.clone());
        let pictures: Pictures = match looker {
            Some((name, describe)) => Box::new(move || Ok(described(pictures()?, &name, &describe))),
            None => pictures,
        };
        let (attachment, item) = paper_keys(target);
        // Decided and set aside under one lock: several calls can arrive at the same moment.
        let (decision, shown, number) = self.papers.with(&self.session, |s| {
            let looked = s
                .question
                .looked
                .entry(attachment.clone())
                .or_insert_with(|| Looked {
                    title: String::new(),
                    total,
                    pages: Vec::new(),
                    coming: 0,
                    allowed: Vec::new(),
                    refused: Vec::new(),
                });
            looked.total = looked.total.max(total);
            let (decision, shown) = (gate(looked, first, last, batch), looked.shown());
            if decision == Gate::Show {
                looked.coming += batch;
            }
            (decision, shown, s.question.number)
        });
        let held = Held {
            papers: Arc::clone(&self.papers),
            session: self.session.clone(),
            question: number,
            attachment: attachment.clone(),
            pages: match decision {
                Gate::Show => (first..first + batch).collect(),
                _ => BTreeSet::new(),
            },
        };
        match decision {
            Gate::Show => {
                let title = self.title(&item);
                if by.is_none() {
                    return held.after(title, pictures);
                }
                // Another model takes longer than one call may.
                let id = self.changes.start(
                    &self.session,
                    Box::new(move || {
                        held.after(title, pictures)
                            .unwrap_or_else(|e| text_result(&e.to_string(), true))
                    }),
                )?;
                self.changes.result(&self.session, &id, wait)
            }
            Gate::Refused => Ok(refusal(shown)),
            Gate::Ask { ceiling } => {
                let title = self.title(&item);
                let total = match total {
                    0 => self.read_port.paper_pages(target).unwrap_or(0),
                    n => n,
                };
                let range = last - first + 1;
                let again = shown + batch > ASK_AGAIN_AT_PAGES;
                let tokens = u64::from(range) * TOKENS_PER_PAGE;
                let mut details = vec![("Paper".to_owned(), title.clone())];
                let mut pages = match first == last {
                    true => first.to_string(),
                    false => format!("{first}\u{2013}{last}"),
                };
                if total > 0 {
                    pages.push_str(&format!(" of {total}"));
                }
                details.push(("Pages".to_owned(), pages));
                if shown > 0 {
                    details.push(("Looked at so far".to_owned(), pages_text(shown)));
                }
                let whose = match &by {
                    Some(name) => {
                        details.push(("Looked at by".to_owned(), name.clone()));
                        "that assistant's"
                    }
                    None => "your assistant's",
                };
                details.push((
                    "Cost".to_owned(),
                    format!(
                        "About {} tokens of {whose} allowance: pictures cost much more than text.",
                        thousands(tokens)
                    ),
                ));
                if by.is_none()
                    && let Some(room) = self.papers.with(&self.session, |s| s.room)
                    && tokens > room
                {
                    details.push((
                        "Too much?".to_owned(),
                        format!(
                            "Probably: the assistant has room for about {} tokens more.",
                            thousands(room)
                        ),
                    ));
                }
                if !again && shown + range > ASK_AGAIN_AT_PAGES {
                    details.push((
                        "Later".to_owned(),
                        format!("Zinc asks again after {ASK_AGAIN_AT_PAGES} pages."),
                    ));
                }
                let more = match (again, range) {
                    (false, _) => pages_text(range),
                    (true, 1) => "1 more page".to_owned(),
                    (true, _) => format!("{range} more pages"),
                };
                let question = format!("Look at {more} as pictures?");
                let asked_title = title.clone();
                let id = self.changes.ask(
                    &self.session,
                    question,
                    details,
                    Box::new(move |allow| {
                        let mut held = held;
                        held.papers.with(&held.session, |s| {
                            if let Some(looked) = s.question.looked.get_mut(&held.attachment) {
                                if allow {
                                    looked.allowed.push((first, last, ceiling));
                                    looked.coming += batch;
                                } else {
                                    looked.refused.push((first, last));
                                }
                            }
                        });
                        if allow {
                            held.pages = (first..first + batch).collect();
                            held.after(asked_title, pictures)
                                .unwrap_or_else(|e| text_result(&e.to_string(), true))
                        } else {
                            refusal(shown)
                        }
                    }),
                    refusal(shown),
                )?;
                self.changes.result(&self.session, &id, wait)
            }
        }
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
                Err("Zinc reads aloud only while you answer a message of the user.".to_owned())
            } else if s.question.read_aloud {
                Err("Zinc already started reading for this message. Do not start it again."
                    .to_owned())
            } else if let ReadingVoice::Missing(why) = &s.voice {
                Err(why.clone())
            } else {
                // Taken under the same lock: two calls can arrive at the same moment.
                s.question.read_aloud = true;
                Ok((s.allowed_voice.clone(), s.question.number))
            };
            (s.voice.clone(), ready)
        });
        let (allowed, number) = match ready {
            Ok(ready) => ready,
            Err(why) => return Ok(text_result(&why, true)),
        };
        let place = match self.read_port.speech_place(target, at) {
            Ok(place) => place,
            Err(e) => {
                self.papers.with(&self.session, |s| {
                    if s.question.number == number {
                        s.question.read_aloud = false;
                    }
                });
                return Ok(text_result(&host_message(&e), true));
            }
        };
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

    /// The answer of `look_at_pages`: pages `first..first+batch` of `total`, wanted up to
    /// `last`.
    pub(crate) fn page_pictures(
        &self,
        target: &ResourceTarget,
        first: u32,
        last: u32,
        batch: u32,
        total: u32,
    ) -> Pictures {
        let read_port = Arc::clone(&self.read_port);
        let target = target.clone();
        let library = self.library_id;
        Box::new(move || {
            let end = first + batch - 1;
            let mut said = format!("Pages {first}\u{2013}{end} of {total}, one picture each.");
            if end < last {
                said.push_str(&format!(
                    " For the next ones call look_at_pages with first={} and last={last}.",
                    end + 1
                ));
            }
            let mut content = vec![json!({ "type": "text", "text": said })];
            for page in first..=end {
                match read_port.page_picture(&target, page) {
                    Ok(data) => content.push(json!({
                        "type": "image", "mimeType": "image/png", "data": data,
                    })),
                    Err(e) => content.push(json!({
                        "type": "text",
                        "text": format!("Page {page} could not be drawn: {}", host_message(&e)),
                    })),
                }
            }
            // Pages of which none could be drawn were not shown.
            let failed = !content.iter().any(|c| c["type"] == "image");
            Ok(json!({
                "content": content,
                "isError": failed,
                "_meta": untrusted_meta(library.get()),
            }))
        })
    }

    pub(crate) fn pages_of(&self, target: &ResourceTarget) -> Result<u32, HostError> {
        self.read_port.paper_pages(target)
    }
}

/// Pages set aside for pictures that are being made: counted as shown once they are, and given
/// back if that never happens.
struct Held {
    papers: Arc<PaperSessions>,
    session: SessionId,
    question: u64,
    attachment: String,
    /// Empty while nothing is set aside.
    pages: BTreeSet<u32>,
}

impl Held {
    fn after(mut self, title: String, pictures: Pictures) -> Result<Value, BrokerError> {
        let result = pictures()?;
        if !result["isError"].as_bool().unwrap_or(false) {
            self.release(Some(title));
        }
        Ok(result)
    }

    /// Ends the reservation; `shown` is the title of the paper when the pages were shown.
    fn release(&mut self, shown: Option<String>) {
        let pages = std::mem::take(&mut self.pages);
        if pages.is_empty() {
            return;
        }
        let mut state = self.papers.lock();
        let Some(looked) = state
            .sessions
            .get_mut(&self.session)
            .filter(|s| s.question.number == self.question)
            .and_then(|s| s.question.looked.get_mut(&self.attachment))
        else {
            return;
        };
        looked.coming = looked.coming.saturating_sub(pages.len() as u32);
        if let Some(title) = shown {
            looked.title = title;
            looked.pages.extend(pages);
            state.version += 1;
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release(None);
    }
}

/// `result` with `name`'s description of its pictures in their place.
fn described(mut result: Value, name: &str, describe: &Describer) -> Value {
    let Some(content) = result["content"].as_array_mut() else {
        return result;
    };
    let pictures: Vec<String> = content
        .iter()
        .filter(|c| c["type"] == "image")
        .filter_map(|c| c["data"].as_str().map(str::to_owned))
        .collect();
    if pictures.is_empty() {
        return result;
    }
    content.retain(|c| c["type"] != "image");
    match describe(pictures) {
        Ok(seen) => content.push(json!({
            "type": "text",
            "text": format!("What {name} saw on these pages:\n{seen}"),
        })),
        Err(why) => {
            content.push(json!({ "type": "text", "text": why }));
            result["isError"] = Value::Bool(true);
        }
    }
    // A client that gets no picture may show this in place of the text, which now says more.
    if let Some(result) = result.as_object_mut() {
        result.remove("structuredContent");
    }
    result
}

fn refusal(shown: u32) -> Value {
    let have = match shown {
        0 => "Answer from the text, or say what you could not see.".to_owned(),
        n => format!(
            "Answer from the {} you saw and the text, and say what you left out.",
            pages_text(n)
        ),
    };
    text_result(
        &format!("The user did not allow more pages as pictures. {have}"),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_without_text_says_that_the_pages_can_be_looked_at() {
        let hinted = |tool: &str, mut result: Value| {
            note_missing_text(tool, &mut result);
            result["content"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["text"].as_str().is_some_and(|t| t.contains("look_at_pages"))))
        };
        let answer = |text: &str| json!({ "content": [{ "type": "text", "text": text }] });
        assert!(hinted("get_fulltext", answer("No full text is indexed for AB: no text.")));
        assert!(!hinted("get_fulltext", answer("The text of the paper.")));
        let pages = |text: &str| {
            json!({
                "content": [{ "type": "text", "text": "..." }],
                "structuredContent": { "pages": [{ "text": "one" }, { "text": text }] },
            })
        };
        assert!(hinted("pdf_inspect", pages(" \n")));
        assert!(!hinted("pdf_inspect", pages("two")));
    }

    #[test]
    fn a_description_is_not_hidden_behind_the_page_details() {
        let page = json!({
            "content": [{ "type": "text", "text": "{}" }, { "type": "image", "data": "AAAA" }],
            "structuredContent": { "page": 1 },
        });
        let describe: Describer = Arc::new(|_| Ok("A red triangle.".to_owned()));
        let result = described(page, "Helper", &describe);
        assert!(result.get("structuredContent").is_none());
        assert_eq!(
            result["content"][1]["text"],
            "What Helper saw on these pages:\nA red triangle."
        );
    }

    fn looked(shown: u32) -> Looked {
        Looked {
            title: String::new(),
            total: 200,
            pages: (1..=shown).collect(),
            coming: 0,
            allowed: Vec::new(),
            refused: Vec::new(),
        }
    }

    #[test]
    fn a_long_range_asks_first_and_again_after_sixty_pages() {
        // Up to fifteen pages of one question ask nothing, one more does.
        assert_eq!(gate(&looked(0), 1, 15, 5), Gate::Show);
        assert_eq!(gate(&looked(10), 11, 15, 5), Gate::Show);
        assert_eq!(gate(&looked(0), 1, 16, 5), Gate::Ask { ceiling: 60 });
        assert_eq!(gate(&looked(15), 16, 16, 1), Gate::Ask { ceiling: 60 });

        let mut whole = looked(55);
        whole.allowed.push((1, 200, 60));
        assert_eq!(gate(&whole, 56, 200, 5), Gate::Show);
        whole.pages.extend(56..=60);
        assert_eq!(gate(&whole, 61, 200, 5), Gate::Ask { ceiling: u32::MAX });
        whole.allowed.push((61, 200, u32::MAX));
        assert_eq!(gate(&whole, 66, 200, 5), Gate::Show);
    }

    #[test]
    fn what_was_allowed_covers_its_range_alone_and_a_refusal_is_not_asked_again() {
        let mut paper = looked(20);
        paper.allowed.push((1, 20, 60));
        assert_eq!(gate(&paper, 1, 5, 5), Gate::Show);
        assert_eq!(gate(&paper, 21, 25, 5), Gate::Ask { ceiling: 60 });
        paper.refused.push((21, 100));
        assert_eq!(gate(&paper, 21, 100, 5), Gate::Refused);
        assert_eq!(gate(&paper, 26, 100, 5), Gate::Refused);
        assert_eq!(gate(&paper, 101, 105, 5), Gate::Ask { ceiling: 60 });
    }
}
