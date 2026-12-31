//! `look_at_pages` and `read_aloud`: what they show and queue, and when they ask the user first.
//! In-memory mocks only.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zn_chat_broker::{
    AttachmentKey, BrokerConfig, ChatBroker, CommitOutcome, CommitRequest, HostCommitPort,
    HostError, HostReadOutput, HostReadPort, LibraryId, LibraryTools, PlaceRequest, ReadTool,
    Phrase, ReadingVoice, ResolvedResource, ResourceLookup, ResourceTarget, ResourceVersion,
    ScopedReadRequest, SessionHandle, SessionScope, SpeechFrom, SpeechPlace,
};

const PAGES: u32 = 100;

/// Keeps calls inside the host, so that several are on their way at once.
#[derive(Debug, Default)]
struct Hold {
    /// Whether calls are kept, and how many are.
    state: Mutex<(bool, usize)>,
    changed: Condvar,
}

impl Hold {
    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        if !state.0 {
            return;
        }
        state.1 += 1;
        self.changed.notify_all();
        while state.0 {
            state = self.changed.wait(state).unwrap();
        }
    }
}

#[derive(Debug, Default)]
struct Host {
    hold: Arc<Hold>,
}

impl HostReadPort for Host {
    fn resolve_resource(&self, _: &ResourceLookup) -> Result<ResolvedResource, HostError> {
        Ok(ResolvedResource {
            library_id: LibraryId::new(1).unwrap(),
            target: ResourceTarget::Attachment {
                library_id: LibraryId::new(1).unwrap(),
                attachment_key: AttachmentKey::new("ATT00001").unwrap(),
                parent_item_key: None,
            },
            version: ResourceVersion::new(1),
        })
    }

    fn names(&self, _: Vec<String>) -> Result<std::collections::HashMap<String, String>, HostError> {
        Ok([("ATT00001".to_owned(), "A Long Report".to_owned())].into())
    }

    fn paper_pages(&self, _: &ResourceTarget) -> Result<u32, HostError> {
        Ok(PAGES)
    }

    fn page_picture(&self, _: &ResourceTarget, page: u32) -> Result<String, HostError> {
        self.hold.pass();
        // The last pages cannot be drawn.
        if page > 95 {
            return Err(HostError::NotFound);
        }
        Ok(format!("picture-{page}"))
    }

    fn speech_place(
        &self,
        _: &ResourceTarget,
        at: &PlaceRequest,
    ) -> Result<SpeechPlace, HostError> {
        self.hold.pass();
        if at.section.as_deref() == Some("Missing") {
            return Err(HostError::NotFound);
        }
        Ok(SpeechPlace {
            from: match (&at.section, at.from_line) {
                (Some(section), _) => SpeechFrom::Section(section.clone()),
                (None, Some(line)) => SpeechFrom::Lines(line, at.to_line),
                (None, None) => SpeechFrom::Beginning,
            },
            start: (0, 3),
            end: Some((1, 9)),
        })
    }

    fn execute_read(&self, _: &ScopedReadRequest) -> Result<HostReadOutput, HostError> {
        Err(HostError::NotFound)
    }
}

impl HostCommitPort for Host {
    fn current_version(&self, _: &ResourceTarget) -> Result<ResourceVersion, HostError> {
        Err(HostError::NotFound)
    }

    fn commit_proposal(&self, _: &CommitRequest) -> Result<CommitOutcome, HostError> {
        Err(HostError::NotFound)
    }
}

impl LibraryTools for Host {
    fn list(&self) -> Result<Vec<Value>, HostError> {
        Ok(Vec::new())
    }

    fn call(&self, _: &str, _: &Value) -> Result<Value, HostError> {
        Err(HostError::NotFound)
    }
}

struct Chat {
    hold: Arc<Hold>,
    broker: ChatBroker,
    session: SessionHandle,
}

impl Chat {
    fn new() -> Self {
        let config = BrokerConfig {
            approval_wait: Duration::from_millis(20),
            ..Default::default()
        };
        let host = Arc::new(Host::default());
        let hold = Arc::clone(&host.hold);
        let (broker, authority) = ChatBroker::new(host.clone(), host, config).unwrap();
        let scope = SessionScope {
            library_id: LibraryId::new(1).unwrap(),
            allowed_items: BTreeSet::new(),
            allowed_notes: BTreeSet::new(),
            allowed_attachments: BTreeSet::from([AttachmentKey::new("ATT00001").unwrap()]),
            attachment_parents: BTreeMap::new(),
            allowed_read_tools: BTreeSet::from([
                ReadTool::PdfRenderPage,
                ReadTool::LookAtPages,
                ReadTool::ReadAloud,
            ]),
            allowed_proposal_kinds: BTreeSet::new(),
            allow_library_scoped_search: false,
            library_access: Default::default(),
        };
        let session = broker
            .create_session(&authority, scope, 600_000, 1_000)
            .unwrap();
        broker
            .activate_session(&authority, &session.session_id, 1_000)
            .unwrap();
        broker
            .papers()
            .begin_question(&session.session_id, ReadingVoice::Free);
        Self {
            hold,
            broker,
            session,
        }
    }

    fn ask_again(&self, voice: ReadingVoice) {
        self.broker
            .papers()
            .begin_question(&self.session.session_id, voice);
    }

    /// Calls a tool; the answer's content.
    fn call(&self, name: &str, args: Value) -> Vec<Value> {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": name, "arguments": args },
        });
        let reply = self
            .broker
            .handle_mcp_jsonrpc(&self.session.token, &request.to_string(), 2_000)
            .expect("an answer");
        let reply: Value = serde_json::from_str(&reply).unwrap();
        reply["result"]["content"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"))
            .clone()
    }

    fn text(&self, name: &str, args: Value) -> String {
        self.call(name, args)[0]["text"].as_str().unwrap().to_owned()
    }

    /// Answers the one question that waits, and returns what the assistant then gets.
    fn answer(&self, allow: bool) -> (BTreeMap<Phrase, Phrase>, Vec<Value>) {
        let queue = Arc::clone(self.broker.changes());
        let waiting = queue.waiting(&self.session.session_id);
        let [card] = waiting.as_slice() else {
            panic!("one question should wait: {waiting:?}");
        };
        assert!(card.alone, "Allow all must not answer it");
        let details = card.details.iter().cloned().collect();
        let tools: Arc<dyn LibraryTools> = Arc::new(Host::default());
        queue.answer(&card.id, allow, &tools);
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let content = self.call("wait_for_approval", json!({ "id": card.id }));
            let pending = content[0]["text"]
                .as_str()
                .is_some_and(|t| t.contains("wait_for_approval"));
            if !pending {
                return (details, content);
            }
            assert!(Instant::now() < until, "no result");
        }
    }

    /// Makes the calls at the same moment, and says how many got as far as the host before any
    /// of them was done there.
    fn at_once(&self, name: &str, calls: Vec<Value>) -> usize {
        let count = calls.len();
        let done = AtomicUsize::new(0);
        *self.hold.state.lock().unwrap() = (true, 0);
        std::thread::scope(|scope| {
            for args in calls {
                scope.spawn(|| {
                    self.call(name, args);
                    done.fetch_add(1, Ordering::SeqCst);
                });
            }
            let until = Instant::now() + Duration::from_secs(10);
            let inside = loop {
                let inside = self.hold.state.lock().unwrap().1;
                if inside + done.load(Ordering::SeqCst) == count {
                    break inside;
                }
                if Instant::now() > until {
                    break usize::MAX;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            self.hold.state.lock().unwrap().0 = false;
            self.hold.changed.notify_all();
            inside
        })
    }

    fn waiting(&self) -> usize {
        self.broker.changes().waiting(&self.session.session_id).len()
    }
}

fn pictures(content: &[Value]) -> Vec<&str> {
    content
        .iter()
        .filter(|c| c["type"] == "image")
        .map(|c| c["data"].as_str().unwrap())
        .collect()
}

fn pages(first: u32, last: u32) -> Value {
    json!({ "key": "ATT00001", "first": first, "last": last })
}

#[test]
fn a_few_pages_are_shown_at_once_five_at_a_time() {
    let chat = Chat::new();
    let content = chat.call("look_at_pages", pages(1, 12));
    assert_eq!(pictures(&content).len(), 5);
    assert!(content[0]["text"].as_str().unwrap().contains("first=6 and last=12"));
    assert_eq!(chat.waiting(), 0);
    let looked = chat.broker.papers().looked(&chat.session.session_id);
    assert_eq!(looked[0].1.pages, vec![1, 2, 3, 4, 5]);
    assert_eq!((looked[0].1.total, looked[0].1.title.as_str()), (PAGES, "A Long Report"));

    chat.broker
        .papers()
        .set_pictures(&chat.session.session_id, false);
    let refused = chat.call("look_at_pages", pages(6, 6));
    assert!(pictures(&refused).is_empty());
    assert!(refused[0]["text"].as_str().unwrap().contains("cannot be given pictures"));
}

#[test]
fn more_than_fifteen_pages_ask_first_and_again_after_sixty() {
    let chat = Chat::new();
    let first = chat.text("look_at_pages", pages(1, 100));
    assert!(first.contains("has not answered"), "{first}");
    let (details, content) = chat.answer(true);
    assert_eq!(details[&Phrase::Pages], Phrase::PageRange { first: 1, last: 100, total: 100 });
    let cost = Phrase::PictureCost { tokens: 180_000, own: true };
    assert_eq!(details[&Phrase::Cost], cost);
    assert_eq!(pictures(&content).len(), 5);

    // The allowed range goes on without a card, up to sixty pages.
    for start in (6..=56).step_by(5) {
        assert_eq!(pictures(&chat.call("look_at_pages", pages(start, 100))).len(), 5);
    }
    assert_eq!(chat.waiting(), 0);
    chat.broker
        .papers()
        .set_room(&chat.session.session_id, Some(20_000));
    let at_sixty = chat.text("look_at_pages", pages(61, 100));
    assert!(at_sixty.contains("has not answered"), "{at_sixty}");
    let (details, content) = chat.answer(false);
    assert_eq!(details[&Phrase::LookedAtSoFar], Phrase::PageCount(60));
    assert_eq!(details[&Phrase::TooMuch], Phrase::Room(20_000));
    assert!(content[0]["text"].as_str().unwrap().contains("60 pages you saw"));
    // Refused once: the assistant is not sent back to the user for it.
    assert!(chat.text("look_at_pages", pages(66, 100)).contains("did not allow"));
    assert_eq!(chat.waiting(), 0);

    // The next question starts over, and the allowance does not carry over.
    chat.ask_again(ReadingVoice::Free);
    assert!(chat.text("look_at_pages", pages(1, 16)).contains("has not answered"));
}

#[test]
fn reading_aloud_starts_once_for_a_message_and_only_while_it_is_answered() {
    let chat = Chat::new();
    let session = &chat.session.session_id;
    let said = chat.text("read_aloud", json!({ "key": "ATT00001", "section": "Methods" }));
    assert!(said.contains("A Long Report") && said.contains("Methods"), "{said}");
    let queued = chat.broker.papers().take_readings(session);
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].place.start, (0, 3));
    let again = chat.text("read_aloud", json!({ "key": "ATT00001" }));
    assert!(again.contains("already started"), "{again}");

    chat.broker.papers().end_question(session);
    let late = chat.text("read_aloud", json!({ "key": "ATT00001" }));
    assert!(late.contains("only while you answer"), "{late}");
    assert!(chat.broker.papers().take_readings(session).is_empty());
}

#[test]
fn lines_are_taken_as_read_paper_spells_them() {
    let chat = Chat::new();
    let args = json!({ "key": "ATT00001", "fromLine": "4", "toLine": "7" });
    let said = chat.text("read_aloud", args);
    assert!(said.contains("lines 4\u{2013}7"), "{said}");
}

#[test]
fn an_online_voice_is_asked_about_once_in_a_conversation() {
    let chat = Chat::new();
    let session = &chat.session.session_id;
    let paid = || ReadingVoice::Paid("alloy \u{2013} OpenAI".to_owned());
    chat.ask_again(paid());
    let asked = chat.text("read_aloud", json!({ "key": "ATT00001" }));
    assert!(asked.contains("has not answered"), "{asked}");
    assert!(chat.broker.papers().take_readings(session).is_empty());
    let (details, content) = chat.answer(true);
    assert_eq!(details[&Phrase::Voice], Phrase::As("alloy \u{2013} OpenAI".to_owned()));
    assert!(content[0]["text"].as_str().unwrap().contains("reading"));
    assert_eq!(chat.broker.papers().take_readings(session).len(), 1);

    chat.ask_again(paid());
    chat.text("read_aloud", json!({ "key": "ATT00001" }));
    assert_eq!(chat.waiting(), 0);
    assert_eq!(chat.broker.papers().take_readings(session).len(), 1);

    // Another conversation asks again.
    let other = Chat::new();
    other.ask_again(paid());
    other.text("read_aloud", json!({ "key": "ATT00001" }));
    let (_, content) = other.answer(false);
    assert!(content[0]["text"].as_str().unwrap().contains("did not allow"));
    assert!(
        other
            .broker
            .papers()
            .take_readings(&other.session.session_id)
            .is_empty()
    );
}

#[test]
fn a_model_chosen_for_pictures_looks_and_the_chat_gets_its_words() {
    let chat = Chat::new();
    let session = &chat.session.session_id;
    // The chat's own assistant takes no pictures; the chosen one looks instead.
    chat.broker.papers().set_pictures(session, false);
    chat.broker.papers().set_looker(
        session,
        Some((
            "Other (small)".to_owned(),
            Arc::new(|pictures: Vec<String>| Ok(format!("{} tables", pictures.len()))),
        )),
    );
    let content = chat.call("look_at_pages", pages(1, 3));
    assert!(pictures(&content).is_empty(), "{content:?}");
    let said = content.last().and_then(|c| c["text"].as_str()).unwrap();
    assert!(said.contains("What Other (small) saw") && said.contains("3 tables"), "{said}");
    assert_eq!(chat.broker.papers().looked(session)[0].1.pages, vec![1, 2, 3]);

    let asked = chat.text("look_at_pages", pages(1, 40));
    assert!(asked.contains("has not answered"), "{asked}");
    let (details, _) = chat.answer(false);
    assert_eq!(details[&Phrase::LookedAtBy], Phrase::As("Other (small)".to_owned()));

    chat.ask_again(ReadingVoice::Free);
    chat.broker.papers().set_looker(
        session,
        Some(("Blind".to_owned(), Arc::new(|_| Err("It cannot see.".to_owned())))),
    );
    let content = chat.call("look_at_pages", pages(1, 2));
    assert_eq!(content.last().unwrap()["text"], "It cannot see.");
    assert!(chat.broker.papers().looked(session).is_empty(), "nothing was seen");
}

fn five_from(first: u32) -> Value {
    json!({ "key": "ATT00001", "first": first, "last": first + 4 })
}

#[test]
fn calls_made_at_once_count_each_others_pages() {
    let chat = Chat::new();
    // Thirty pages in six calls: fifteen go out, the rest asks.
    let calls = (0..6).map(|i| five_from(1 + 5 * i)).collect();
    assert_eq!(chat.at_once("look_at_pages", calls), 3);
    assert_eq!(chat.waiting(), 3);

    // The same once a whole paper is allowed: at sixty it asks again.
    let chat = Chat::new();
    chat.text("look_at_pages", json!({ "key": "ATT00001", "first": 1, "last": 90 }));
    chat.answer(true);
    let calls = (1..15).map(|i| json!({ "key": "ATT00001", "first": 1 + 5 * i, "last": 90 })).collect();
    assert_eq!(chat.at_once("look_at_pages", calls), 11);
    assert_eq!(chat.waiting(), 3);
}

#[test]
fn pages_that_could_not_be_drawn_are_not_counted() {
    let chat = Chat::new();
    for _ in 0..3 {
        chat.text("look_at_pages", five_from(96));
    }
    let content = chat.call("look_at_pages", json!({ "key": "ATT00001", "first": 1, "last": 15 }));
    assert_eq!(pictures(&content).len(), 5);
    assert_eq!(chat.waiting(), 0);
}

#[test]
fn one_more_page_is_asked_about_as_one_page() {
    let chat = Chat::new();
    for first in [1, 6, 11] {
        chat.text("look_at_pages", json!({ "key": "ATT00001", "first": first, "last": 15 }));
    }
    chat.text("look_at_pages", json!({ "key": "ATT00001", "first": 16, "last": 16 }));
    let waiting = chat.broker.changes().waiting(&chat.session.session_id);
    assert_eq!(waiting[0].title, Phrase::LookAtPages { pages: 1, more: false });
}

#[test]
fn two_calls_at_once_start_one_reading() {
    let chat = Chat::new();
    let call = json!({ "key": "ATT00001" });
    assert_eq!(chat.at_once("read_aloud", vec![call.clone(), call.clone()]), 1);
    assert_eq!(chat.broker.papers().take_readings(&chat.session.session_id).len(), 1);

    // A part that is not there leaves the message its one reading.
    chat.ask_again(ReadingVoice::Free);
    chat.text("read_aloud", json!({ "key": "ATT00001", "section": "Missing" }));
    chat.text("read_aloud", call);
    assert_eq!(chat.broker.papers().take_readings(&chat.session.session_id).len(), 1);
}
