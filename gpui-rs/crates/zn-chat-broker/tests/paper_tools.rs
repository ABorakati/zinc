//! `read_aloud`: what it queues, and when it asks the user first.
//! In-memory mocks only.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zn_chat_broker::{
    AttachmentKey, BrokerConfig, ChatBroker, CommitOutcome, CommitRequest, HostCommitPort,
    HostError, HostReadOutput, HostReadPort, LibraryId, LibraryTools, PlaceRequest, ReadTool,
    ReadingVoice, ResolvedResource, ResourceLookup, ResourceTarget, ResourceVersion,
    ScopedReadRequest, SessionHandle, SessionScope, SpeechPlace,
};

#[derive(Debug)]
struct Host;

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

    fn speech_place(
        &self,
        _: &ResourceTarget,
        at: &PlaceRequest,
    ) -> Result<SpeechPlace, HostError> {
        Ok(SpeechPlace {
            from: match (&at.section, at.from_line) {
                (Some(section), _) => section.clone(),
                (None, Some(line)) => format!("line {line} to {:?}", at.to_line),
                (None, None) => "the beginning".to_owned(),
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
    broker: ChatBroker,
    session: SessionHandle,
}

impl Chat {
    fn new() -> Self {
        let config = BrokerConfig {
            approval_wait: Duration::from_millis(20),
            ..Default::default()
        };
        let host = Arc::new(Host);
        let (broker, authority) = ChatBroker::new(host.clone(), host, config).unwrap();
        let scope = SessionScope {
            library_id: LibraryId::new(1).unwrap(),
            allowed_items: BTreeSet::new(),
            allowed_notes: BTreeSet::new(),
            allowed_attachments: BTreeSet::from([AttachmentKey::new("ATT00001").unwrap()]),
            attachment_parents: BTreeMap::new(),
            allowed_read_tools: BTreeSet::from([ReadTool::ReadAloud]),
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
        Self { broker, session }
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
    fn answer(&self, allow: bool) -> (BTreeMap<String, String>, Vec<Value>) {
        let queue = Arc::clone(self.broker.changes());
        let waiting = queue.waiting(&self.session.session_id);
        let [card] = waiting.as_slice() else {
            panic!("one question should wait: {waiting:?}");
        };
        assert!(card.alone, "Allow all must not answer it");
        let details = card.details.iter().cloned().collect();
        let tools: Arc<dyn LibraryTools> = Arc::new(Host);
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

    fn waiting(&self) -> usize {
        self.broker.changes().waiting(&self.session.session_id).len()
    }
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
    assert!(said.contains("line 4 to Some(7)"), "{said}");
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
    assert_eq!(details["Voice"], "alloy \u{2013} OpenAI");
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
