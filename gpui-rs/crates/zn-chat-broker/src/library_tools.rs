//! Zinc's own MCP tools, for a conversation about the whole library.
//!
//! The host passes calls on to Zinc's MCP server, so a chat always has the same tools as an
//! outside assistant. Reading runs at once. A call that changes something waits in
//! [`ChangeQueue`] until the user has answered it in the sidebar.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::attachments::{agent_file_name, is_new_agent_file_in_group};

use crate::error::BrokerError;
use crate::host::HostError;
use crate::scope::ItemKey;
use crate::token::SessionId;

/// The tool an assistant calls again when the user needs longer than one call may take.
pub const WAIT_TOOL: &str = "wait_for_approval";

/// Shown with the question about AI notes in a group library.
pub const SHARED_FILE_NOTE: &str = "Everyone in the group will see this file.";
/// Assistants give up on a tool after about a minute.
pub const DEFAULT_APPROVAL_WAIT: Duration = Duration::from_secs(45);
const MAX_WAITING: usize = 20;
const MAX_DETAILS: usize = 24;
const MAX_VALUE_CHARS: usize = 2_000;

/// Zinc's MCP tools, as the host offers them.
pub trait LibraryTools: Send + Sync + std::fmt::Debug {
    /// Tool definitions, as in the `tools` of an MCP `tools/list` answer.
    fn list(&self) -> Result<Vec<Value>, HostError>;
    /// Runs one tool and returns its MCP result.
    fn call(&self, name: &str, args: &Value) -> Result<Value, HostError>;
}

/// A change that waits for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingChange {
    pub id: String,
    /// What it does, for example "Add tags".
    pub title: String,
    /// Label and value, with papers and collections by name.
    pub details: Vec<(String, String)>,
    /// It removes or replaces something.
    pub destructive: bool,
}

enum State {
    Waiting,
    Running,
    Done(Value),
}

struct Entry {
    session: SessionId,
    view: WaitingChange,
    tool: String,
    args: Value,
    state: State,
}

#[derive(Default)]
struct Changes {
    next: u64,
    applied: u64,
    entries: BTreeMap<u64, Entry>,
}

/// The changes assistants asked for. Shared by the broker and the sidebar's controller.
#[derive(Default)]
pub struct ChangeQueue {
    changes: Mutex<Changes>,
    answered: Condvar,
}

fn id_text(number: u64) -> String {
    format!("change-{number}")
}

fn id_number(id: &str) -> Option<u64> {
    id.strip_prefix("change-")?.parse().ok()
}

impl ChangeQueue {
    fn lock(&self) -> MutexGuard<'_, Changes> {
        self.changes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn add(
        &self,
        session: &SessionId,
        tool: &str,
        args: Value,
        title: String,
        details: Vec<(String, String)>,
        destructive: bool,
    ) -> Result<String, BrokerError> {
        let mut changes = self.lock();
        let waiting = changes
            .entries
            .values()
            .filter(|e| e.session == *session && matches!(e.state, State::Waiting))
            .count();
        if waiting >= MAX_WAITING {
            return Err(BrokerError::LimitExceeded(
                "too many changes wait for the user; wait for the answers first",
            ));
        }
        changes.next += 1;
        let number = changes.next;
        let id = id_text(number);
        changes.entries.insert(
            number,
            Entry {
                session: session.clone(),
                view: WaitingChange {
                    id: id.clone(),
                    title,
                    details,
                    destructive,
                },
                tool: tool.to_owned(),
                args,
                state: State::Waiting,
            },
        );
        Ok(id)
    }

    /// The result of change `id`, or a request to ask again when the user needs longer than `wait`.
    pub(crate) fn result(
        &self,
        session: &SessionId,
        id: &str,
        wait: Duration,
    ) -> Result<Value, BrokerError> {
        let unknown = BrokerError::InvalidArgument("unknown change id");
        let Some(number) = id_number(id) else {
            return Err(unknown);
        };
        let deadline = Instant::now() + wait;
        let mut changes = self.lock();
        loop {
            let running = match changes.entries.get(&number) {
                Some(entry) if entry.session == *session => match entry.state {
                    State::Done(_) => {
                        return match changes.entries.remove(&number).map(|e| e.state) {
                            Some(State::Done(result)) => Ok(result),
                            _ => Err(unknown),
                        };
                    }
                    State::Running => true,
                    State::Waiting => false,
                },
                _ => return Err(unknown),
            };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let what = if running {
                    "The user allowed this change and Zinc is still working on it."
                } else {
                    "The user has not answered yet. The question is open in Zinc."
                };
                return Ok(text_result(
                    &format!("{what} Call {WAIT_TOOL} with id \"{id}\" to get the result."),
                    false,
                ));
            }
            changes = self
                .answered
                .wait_timeout(changes, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Changes of `session` that wait for the user, oldest first.
    pub fn waiting(&self, session: &SessionId) -> Vec<WaitingChange> {
        self.lock()
            .entries
            .values()
            .filter(|e| e.session == *session && matches!(e.state, State::Waiting))
            .map(|e| e.view.clone())
            .collect()
    }

    /// How many changes ran since the start.
    pub fn applied(&self) -> u64 {
        self.lock().applied
    }

    /// The user's answer. An allowed change runs on its own thread, once.
    pub fn answer(self: &Arc<Self>, id: &str, allow: bool, tools: &Arc<dyn LibraryTools>) {
        let Some(number) = id_number(id) else { return };
        let (tool, args) = {
            let mut changes = self.lock();
            let Some(entry) = changes
                .entries
                .get_mut(&number)
                .filter(|e| matches!(e.state, State::Waiting))
            else {
                return;
            };
            if !allow {
                entry.state = State::Done(refused());
                drop(changes);
                self.answered.notify_all();
                return;
            }
            entry.state = State::Running;
            (entry.tool.clone(), entry.args.clone())
        };
        let (queue, tools) = (Arc::clone(self), Arc::clone(tools));
        let run = move || {
            let result = tools
                .call(&tool, &args)
                .unwrap_or_else(|e| text_result(&host_message(&e), true));
            queue.finish(number, result);
        };
        if thread::Builder::new()
            .name("zn-chat-change".to_owned())
            .spawn(run)
            .is_err()
        {
            self.finish(
                number,
                text_result("Zinc could not start this change.", true),
            );
        }
    }

    fn finish(&self, number: u64, result: Value) {
        let mut changes = self.lock();
        changes.applied += 1;
        if let Some(entry) = changes.entries.get_mut(&number) {
            entry.state = State::Done(result);
        }
        drop(changes);
        self.answered.notify_all();
    }

    /// Refuses everything of `session` that waits, for example because the user pressed Stop.
    pub fn refuse_waiting(&self, session: &SessionId) {
        let mut changes = self.lock();
        for entry in changes.entries.values_mut() {
            if entry.session == *session && matches!(entry.state, State::Waiting) {
                entry.state = State::Done(refused());
            }
        }
        drop(changes);
        self.answered.notify_all();
    }
}

fn refused() -> Value {
    text_result(
        "The user did not allow this change, so nothing was changed. Do not try it again unless the user asks for it.",
        true,
    )
}

pub(crate) fn text_result(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

pub(crate) fn host_message(error: &HostError) -> String {
    match error {
        HostError::NotFound => "Not found.".to_owned(),
        HostError::Conflict => "It changed in the meantime.".to_owned(),
        HostError::Unavailable(m) | HostError::Denied(m) | HostError::Internal(m) => m.clone(),
    }
}

pub(crate) fn wait_tool_def() -> Value {
    json!({
        "name": WAIT_TOOL,
        "title": "Wait for approval",
        "description": "Returns the result of a change that was still waiting for the user's answer.",
        "inputSchema": {
            "type": "object",
            "properties": { "id": { "type": "string", "description": "The change id from the earlier answer" } },
            "required": ["id"],
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    })
}

pub(crate) fn def_name(def: &Value) -> Option<&str> {
    def.get("name")?.as_str()
}

fn hint(def: &Value, name: &str) -> bool {
    def.get("annotations")
        .and_then(|a| a.get(name))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Whether the call `name(args)` changes the library or writes a file, so the user must allow it.
///
/// Zinc reads a missing or `null` argument as not given, and may turn text such as "true" into a
/// value. So only the exact forms that cannot change anything are let through.
pub(crate) fn needs_approval(def: &Value, args: &Value) -> bool {
    if hint(def, "readOnlyHint") {
        return false;
    }
    let absent = |key: &str| args.get(key).is_none_or(Value::is_null);
    let op = args.get("op").and_then(Value::as_str);
    // Without a confirmation, these answer with what they would delete.
    let preview = op == Some("delete") && (absent("confirm") || args["confirm"] == json!(false));
    match def_name(def).unwrap_or_default() {
        "export_items" => !absent("outputPath"),
        "import_items" => args.get("dryRun") != Some(&json!(true)),
        "manage_notes" => op != Some("get"),
        "manage_tags" => op != Some("list") && !preview,
        "manage_collections" => !preview,
        // They can save a citation style, which is not part of the library.
        "format_bibliography" | "format_document" => false,
        // The user's own AI notes need no question. The broker asks about a new file in a group.
        "create_agent_file" | "agent_file_changed" => false,
        _ => true,
    }
}

/// What the user has to allow before `def` runs with `args`, for a caller that asks in its own way:
/// a title, and label and value lines with papers and collections by name. `None` if the call
/// changes nothing.
pub fn change_to_allow(
    db: &dyn SqlBackend,
    def: &Value,
    args: &Value,
) -> Option<(String, Vec<(String, String)>)> {
    let shared = agent_file_to_create(def_name(def).unwrap_or_default(), args)
        .is_some_and(|(place, file)| is_new_agent_file_in_group(db, &place, &file).unwrap_or(true));
    if !shared && !needs_approval(def, args) {
        return None;
    }
    // Without the names, the lines show the keys.
    let names = names_of(db, &keys_in(args)).unwrap_or_default();
    let mut details = details(def, args, &names);
    if shared {
        describe_shared_file(&mut details);
    }
    Some((title(def, args), details))
}

/// The collection or paper, and the file name, that a call of `create_agent_file` names.
pub(crate) fn agent_file_to_create(tool: &str, args: &Value) -> Option<(String, String)> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).filter(|v| !v.is_empty());
    let place = text("collectionKey").or(text("itemKey")).filter(|_| tool == "create_agent_file")?;
    Some((place.to_owned(), agent_file_name(text("name"))))
}

/// Says who gets the file, and leaves out its text, which can be several pages long.
pub(crate) fn describe_shared_file(details: &mut Vec<(String, String)>) {
    details.retain(|(label, _)| label != "Text");
    details.push(("Group".to_owned(), SHARED_FILE_NOTE.to_owned()));
}

/// Titles of papers and names of collections.
pub(crate) fn names_of(db: &dyn SqlBackend, keys: &[String]) -> CoreResult<HashMap<String, String>> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = db.query_rows(
        "SELECT key, title AS name FROM items
         WHERE key IN (SELECT value FROM json_each(?1))
         UNION ALL
         SELECT key, name FROM collections
         WHERE key IN (SELECT value FROM json_each(?1))",
        &[SqlValue::Text(json!(keys).to_string())],
    )?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let name = r.get_str("name").filter(|n| !n.is_empty())?;
            Some((r.get_str("key")?.to_owned(), name.to_owned()))
        })
        .collect())
}

/// Whether some call of this tool needs no approval, so a read-only conversation gets it too.
pub(crate) fn can_read(def: &Value) -> bool {
    hint(def, "readOnlyHint")
        || matches!(
            def_name(def),
            Some(
                "export_items"
                    | "import_items"
                    | "manage_notes"
                    | "manage_tags"
                    | "format_bibliography"
                    | "format_document"
            )
        )
}

pub(crate) fn is_destructive(def: &Value, args: &Value) -> bool {
    hint(def, "destructiveHint")
        && !matches!(
            args.get("op").and_then(Value::as_str),
            Some("create" | "append")
        )
}

/// What a call of a tool with several actions does, in words.
fn action_title(def: &Value, args: &Value) -> Option<&'static str> {
    let op = args.get("op").and_then(Value::as_str)?;
    Some(match (def_name(def)?, op) {
        ("manage_notes", "create") => "Create a note",
        ("manage_notes", "append") => "Add to a note",
        ("manage_notes", "update") => "Change a note",
        ("manage_collections", "update") => "Change a collection",
        ("manage_collections", "delete") => "Delete a collection",
        ("manage_tags", "rename") => "Rename a tag",
        ("manage_tags", "delete") => "Delete tags",
        _ => return None,
    })
}

pub(crate) fn title(def: &Value, args: &Value) -> String {
    action_title(def, args)
        .or_else(|| {
            def.get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.trim().is_empty())
        })
        .map_or_else(|| words(def_name(def).unwrap_or("Change")), str::to_owned)
}

/// Whether an argument holds library keys: `key`, `itemKeys`, `parentKey`. A tag or a title may
/// look like a key and must stay as it is.
fn holds_keys(argument: &str) -> bool {
    matches!(argument, "key" | "keys") || argument.ends_with("Key") || argument.ends_with("Keys")
}

/// Every library key in `args`, to look up its name.
pub(crate) fn keys_in(args: &Value) -> Vec<String> {
    fn visit(value: &Value, in_keys: bool, out: &mut Vec<String>) {
        match value {
            Value::String(s) if in_keys && ItemKey::new(s).is_ok() && !out.contains(s) => {
                out.push(s.clone());
            }
            Value::Array(values) => values.iter().for_each(|v| visit(v, in_keys, out)),
            Value::Object(map) => map.iter().for_each(|(k, v)| visit(v, holds_keys(k), out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    visit(args, false, &mut out);
    out
}

/// The arguments as label and value lines for the user.
pub(crate) fn details(
    def: &Value,
    args: &Value,
    names: &HashMap<String, String>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Value::Object(map) = args {
        // The title already says it.
        let skip = action_title(def, args).map(|_| "op");
        add_details(map, skip, names, &mut out);
    }
    if out.len() > MAX_DETAILS {
        let more = out.len() - (MAX_DETAILS - 1);
        out.truncate(MAX_DETAILS - 1);
        out.push(("More".to_owned(), format!("{more} more details")));
    }
    out
}

fn add_details(
    map: &Map<String, Value>,
    skip: Option<&str>,
    names: &HashMap<String, String>,
    out: &mut Vec<(String, String)>,
) {
    for (key, value) in map {
        match value {
            Value::Null => {}
            _ if skip == Some(key.as_str()) => {}
            // Such as the `fields` of `update_item`: each field is its own line.
            Value::Object(inner) if !inner.is_empty() => add_details(inner, None, names, out),
            _ => {
                let label = match key.as_str() {
                    "key" | "keys" | "itemKey" | "itemKeys" => "For".to_owned(),
                    "parentKey" => "Under".to_owned(),
                    "op" => "Action".to_owned(),
                    "markdown" | "html" => "Text".to_owned(),
                    other => words(other.trim_end_matches("Key")),
                };
                let names = holds_keys(key).then_some(names);
                out.push((label, clip(&plain(value, names))));
            }
        }
    }
}

fn plain(value: &Value, names: Option<&HashMap<String, String>>) -> String {
    match value {
        Value::String(s) => names.and_then(|n| n.get(s)).unwrap_or(s).clone(),
        Value::Bool(true) => "yes".to_owned(),
        Value::Bool(false) => "no".to_owned(),
        Value::Array(values) => values
            .iter()
            .map(|v| plain(v, names))
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_VALUE_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// `newCollectionName` and `add_tags` as "New collection name" and "Add tags".
fn words(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut after_lower = false;
    for c in name.chars() {
        if c == '_' || c == '-' {
            out.push(' ');
            after_lower = false;
        } else if c.is_ascii_uppercase() && after_lower {
            out.push(' ');
            out.push(c.to_ascii_lowercase());
            after_lower = false;
        } else {
            after_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
            out.push(if out.is_empty() {
                c.to_ascii_uppercase()
            } else {
                c
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(name: &str, read_only: bool, destructive: bool) -> Value {
        json!({ "name": name, "annotations": { "readOnlyHint": read_only, "destructiveHint": destructive } })
    }

    #[test]
    fn only_calls_that_cannot_change_anything_skip_the_question() {
        let asks = |name: &str, args: Value| needs_approval(&def(name, false, true), &args);
        assert!(!needs_approval(&def("get_item", true, false), &json!({})));
        for (name, args) in [
            ("add_tags", json!({ "key": "ABCD1234" })),
            ("export_items", json!({ "outputPath": "C:/x.bib" })),
            ("import_items", json!({})),
            ("import_items", json!({ "dryRun": "true" })),
            ("manage_notes", json!({ "op": "create" })),
            ("manage_notes", json!({})),
            ("manage_tags", json!({ "op": "delete", "confirm": true })),
            // Zinc may read this text as `true`.
            ("manage_tags", json!({ "op": "delete", "confirm": "true" })),
            ("manage_tags", json!({ "op": "rename" })),
            ("manage_collections", json!({ "op": "update" })),
            ("some_plugin__tool", json!({ "op": "get" })),
        ] {
            assert!(asks(name, args.clone()), "{name} {args}");
        }
        for (name, args) in [
            ("export_items", json!({ "format": "bibtex" })),
            ("export_items", json!({ "outputPath": null })),
            ("import_items", json!({ "dryRun": true })),
            ("manage_notes", json!({ "op": "get" })),
            ("manage_tags", json!({ "op": "list" })),
            ("manage_tags", json!({ "op": "delete" })),
            (
                "manage_collections",
                json!({ "op": "delete", "confirm": false }),
            ),
            ("format_bibliography", json!({})),
            ("create_agent_file", json!({ "itemKey": "ABCD1234" })),
        ] {
            assert!(!asks(name, args.clone()), "{name} {args}");
        }
    }

    #[test]
    fn details_name_papers_and_list_each_field() {
        let args = json!({
            "key": "ABCD1234",
            "fields": { "publicationTitle": "BMJ", "DOI": "10.1/x" },
            "tags": ["a", "ABCD1234"],
            "dryRun": false,
            "library": null
        });
        assert_eq!(keys_in(&args), ["ABCD1234"]);
        let names = HashMap::from([("ABCD1234".to_owned(), "A paper".to_owned())]);
        let mut lines = details(&def("update_item", false, true), &args, &names);
        lines.sort();
        let expected = [
            ("DOI", "10.1/x"),
            ("Dry run", "no"),
            ("For", "A paper"),
            ("Publication title", "BMJ"),
            ("Tags", "a, ABCD1234"),
        ];
        assert_eq!(lines, expected.map(|(a, b)| (a.to_owned(), b.to_owned())));
    }

    #[test]
    fn a_change_is_described_with_names_from_the_library_and_reading_is_none() {
        let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:").unwrap();
        db.execute("INSERT INTO collections(key, name) VALUES('COLL0001', 'Thesis')", &[]).unwrap();
        let args = json!({ "collectionKey": "COLL0001" });
        let (title, details) =
            change_to_allow(&db, &def("add_to_collection", false, false), &args).unwrap();
        assert_eq!(title, "Add to collection");
        assert_eq!(details, [("Collection".to_owned(), "Thesis".to_owned())]);
        assert!(change_to_allow(&db, &def("get_item", true, false), &args).is_none());
        let notes = |args: Value| change_to_allow(&db, &def("create_agent_file", false, false), &args);
        assert!(notes(args.clone()).is_none(), "the user's own AI notes");
        db.execute_batch(
            "INSERT INTO libraries(id, type, group_id, name) VALUES(2, 'group', 7, 'Ours');
             INSERT INTO collections(key, name, library_id) VALUES('GROUP001', 'Shared papers', 2);",
        )
        .unwrap();
        let (_, details) = notes(json!({ "collectionKey": "GROUP001", "text": "Long." })).unwrap();
        let expected = [("Collection", "Shared papers"), ("Group", SHARED_FILE_NOTE)];
        assert_eq!(details, expected.map(|(a, b)| (a.to_owned(), b.to_owned())));
        // What a plugin says about its tool does not come from here: no hints, so it asks.
        assert!(change_to_allow(&db, &json!({ "name": "some_plugin__read" }), &json!({})).is_some());
    }

    #[test]
    fn title_says_what_the_call_does() {
        let notes = def("manage_notes", false, true);
        let args = json!({ "op": "create", "markdown": "Hello" });
        assert_eq!(title(&notes, &args), "Create a note");
        let lines = details(&notes, &args, &HashMap::new());
        assert_eq!(lines, [("Text".to_owned(), "Hello".to_owned())]);
        // An action without its own title stays visible.
        let args = json!({ "op": "other" });
        assert_eq!(title(&notes, &args), "Manage notes");
        let lines = details(&notes, &args, &HashMap::new());
        assert_eq!(lines, [("Action".to_owned(), "other".to_owned())]);
    }

    #[derive(Debug, Default)]
    struct Fake(Mutex<Vec<String>>);

    impl LibraryTools for Fake {
        fn list(&self) -> Result<Vec<Value>, HostError> {
            Ok(Vec::new())
        }
        fn call(&self, name: &str, _args: &Value) -> Result<Value, HostError> {
            self.0.lock().unwrap().push(name.to_owned());
            Ok(text_result("done", false))
        }
    }

    #[test]
    fn a_change_runs_once_and_only_after_the_user_allowed_it() {
        let fake = Arc::new(Fake::default());
        let tools: Arc<dyn LibraryTools> = Arc::clone(&fake) as _;
        let queue = Arc::new(ChangeQueue::default());
        let me: SessionId = serde_json::from_value(json!("sess_me")).unwrap();
        let other: SessionId = serde_json::from_value(json!("sess_other")).unwrap();
        let ask = |tool: &str| {
            queue
                .add(&me, tool, json!({}), "Add tags".into(), Vec::new(), false)
                .unwrap()
        };

        let id = ask("add_tags");
        let early = queue.result(&me, &id, Duration::ZERO).unwrap();
        assert!(early.to_string().contains(WAIT_TOOL));
        assert!(fake.0.lock().unwrap().is_empty());
        assert_eq!(queue.waiting(&me).len(), 1);
        assert!(queue.waiting(&other).is_empty());
        assert!(queue.result(&other, &id, Duration::ZERO).is_err());

        queue.answer(&id, true, &tools);
        queue.answer(&id, true, &tools);
        let result = queue.result(&me, &id, Duration::from_secs(5)).unwrap();
        assert!(result.to_string().contains("done"));
        assert_eq!(*fake.0.lock().unwrap(), ["add_tags"]);
        assert_eq!(queue.applied(), 1);
        assert!(queue.result(&me, &id, Duration::ZERO).is_err());

        let id = ask("trash_item");
        queue.answer(&id, false, &tools);
        let result = queue.result(&me, &id, Duration::ZERO).unwrap();
        assert_eq!(result["isError"], true);
        let id = ask("trash_item");
        queue.refuse_waiting(&me);
        queue.answer(&id, true, &tools);
        let result = queue.result(&me, &id, Duration::ZERO).unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(*fake.0.lock().unwrap(), ["add_tags"]);
    }
}
