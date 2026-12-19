//! Parity tests for `core/test/mcp/plugin-tools.test.ts` and `core/test/mcp/schema-cache.test.ts`.

use super::*;
use crate::mcp::tools::{call_any_tool, list_all_tools, McpOptions};
use serde_json::json;
use std::cell::{Cell, RefCell};
use zn_base::error::CoreError;
use zn_base::traits::SqlBackend;
use zn_db::db::rusqlite_backend::RusqliteBackend;

type Reply = Box<dyn Fn(&str, &Map<String, Value>) -> CoreResult<String>>;

/// A scripted provider: its tools can change between calls, listing can fail, and every call is recorded.
struct Fake {
    sources: RefCell<Vec<PluginToolSource>>,
    fail_list: Cell<bool>,
    calls: RefCell<Vec<(String, String, Value)>>,
    reply: RefCell<Reply>,
}

impl Fake {
    fn new() -> Self {
        Self {
            sources: RefCell::new(sample_sources()),
            fail_list: Cell::new(false),
            calls: RefCell::new(Vec::new()),
            reply: RefCell::new(Box::new(|tool, args| {
                Ok(json!({ "tool": tool, "args": args }).to_string())
            })),
        }
    }

    fn set_reply(&self, f: impl Fn(&str, &Map<String, Value>) -> CoreResult<String> + 'static) {
        *self.reply.borrow_mut() = Box::new(f);
    }
}

impl PluginToolProvider for Fake {
    fn list(&self) -> CoreResult<Vec<PluginToolSource>> {
        if self.fail_list.get() {
            return Err(CoreError::Io("provider is broken".into()));
        }
        Ok(self.sources.borrow().clone())
    }

    fn call(&self, plugin: &str, tool: &str, args: &Map<String, Value>) -> CoreResult<String> {
        self.calls.borrow_mut().push((
            plugin.to_owned(),
            tool.to_owned(),
            Value::Object(args.clone()),
        ));
        (**self.reply.borrow())(tool, args)
    }
}

fn tool(name: &str, schema: Value, annotations: Option<PluginToolAnnotations>) -> PluginTool {
    PluginTool {
        name: name.into(),
        description: format!("{name} description."),
        input_schema: schema,
        output_schema: None,
        annotations,
    }
}

fn sample_sources() -> Vec<PluginToolSource> {
    let mut count = tool(
        "count_tagged",
        json!({
            "type": "object",
            "properties": {
                "tag": { "type": "string", "minLength": 1 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 10 }
            },
            "required": ["tag"],
            "additionalProperties": false
        }),
        Some(PluginToolAnnotations {
            read_only: Some(true),
            destructive: None,
            idempotent: Some(true),
        }),
    );
    count.description = "Count items with a tag.".into();
    let add_tag = tool(
        "add_tag",
        json!({ "type": "object", "properties": { "key": { "type": "string" } }, "required": ["key"] }),
        Some(PluginToolAnnotations {
            read_only: None,
            destructive: Some(false),
            idempotent: Some(true),
        }),
    );
    let wipe = tool("wipe", json!({ "type": "object", "properties": {} }), None);
    let mut stats = tool(
        "stats",
        json!({ "type": "object", "properties": {} }),
        Some(PluginToolAnnotations {
            read_only: Some(true),
            destructive: None,
            idempotent: None,
        }),
    );
    stats.output_schema = Some(json!({
        "type": "object",
        "properties": { "n": { "type": "integer" } },
        "required": ["n"]
    }));
    vec![PluginToolSource {
        id: "mcp-tools@zinc.example".into(),
        name: "MCP Tools".into(),
        tools: vec![count, add_tag, wipe, stats],
    }]
}

fn opts_for(f: &Fake) -> McpOptions<'_> {
    McpOptions {
        plugin_tools: Some(f),
        ..Default::default()
    }
}

const BUILTIN_COUNT: usize = crate::mcp::tools::BUILTIN_TOOL_NAMES.len();

// ---------------------------------------------------------------- tools/list

#[test]
fn tools_list_has_library_and_plugin_tools_with_names_descriptions_schemas_and_annotation_defaults()
{
    let f = Fake::new();
    let tools = list_all_tools(&opts_for(&f));
    assert_eq!(tools.len(), BUILTIN_COUNT + 4);
    let by = |name: &str| {
        tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert!(tools.iter().any(|t| t.name == "search_library"));

    let count = by("mcp-tools__count_tagged");
    assert_eq!(count.description, "[MCP Tools] Count items with a tag.");
    assert_eq!(count.input_schema["type"], "object");
    assert_eq!(count.input_schema["required"], json!(["tag"]));
    assert!(count.annotations.read_only_hint);
    assert!(!count.annotations.destructive_hint);
    assert!(count.annotations.idempotent_hint);
    assert!(!count.annotations.open_world_hint);

    let add = by("mcp-tools__add_tag");
    assert!(!add.annotations.read_only_hint);
    assert!(!add.annotations.destructive_hint);
    assert!(add.annotations.idempotent_hint);

    // destructive defaults to true for a tool that is not read-only and does not say otherwise
    let wipe = by("mcp-tools__wipe");
    assert!(!wipe.annotations.read_only_hint);
    assert!(wipe.annotations.destructive_hint);
    assert!(!wipe.annotations.idempotent_hint);

    let stats = by("mcp-tools__stats");
    assert_eq!(
        stats.output_schema.as_ref().unwrap()["required"],
        json!(["n"])
    );
}

#[test]
fn no_provider_empty_provider_and_a_plugin_that_went_away_list_no_plugin_tools() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();

    // no provider at all
    assert_eq!(list_all_tools(&McpOptions::default()).len(), BUILTIN_COUNT);

    // an empty provider
    let empty = Fake::new();
    empty.sources.borrow_mut().clear();
    assert_eq!(list_all_tools(&opts_for(&empty)).len(), BUILTIN_COUNT);

    // a plugin that was disabled while the connection stayed open
    let f = Fake::new();
    let opts = opts_for(&f);
    assert_eq!(list_all_tools(&opts).len(), BUILTIN_COUNT + 4);
    f.sources.borrow_mut().clear();
    assert_eq!(list_all_tools(&opts).len(), BUILTIN_COUNT);
    // and a call to it fails: it is not a tool any more
    let r = call_any_tool(
        &db,
        "mcp-tools__count_tagged",
        &json!({ "tag": "x" }),
        &opts,
    );
    assert_eq!(r.is_error, Some(true));
    assert!(f.calls.borrow().is_empty());
}

#[test]
fn a_changed_provider_shows_up_on_the_very_next_listing() {
    let f = Fake::new();
    let opts = opts_for(&f);
    assert_eq!(list_all_tools(&opts).len(), BUILTIN_COUNT + 4);
    f.sources.borrow_mut()[0].tools.truncate(1);
    let names: Vec<String> = list_all_tools(&opts).into_iter().map(|t| t.name).collect();
    assert_eq!(names.len(), BUILTIN_COUNT + 1);
    assert!(names.contains(&"mcp-tools__count_tagged".to_owned()));
    assert!(!names.contains(&"mcp-tools__wipe".to_owned()));
}

// ---------------------------------------------------------------- tools/call

#[test]
fn arguments_are_validated_before_the_plugin_runs_and_the_error_says_what_is_wrong() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let f = Fake::new();
    let opts = opts_for(&f);
    let name = "mcp-tools__count_tagged";

    let missing = call_any_tool(&db, name, &json!({}), &opts);
    assert_eq!(missing.is_error, Some(true));
    assert!(missing.content[0].text.contains("Invalid arguments"));
    assert!(missing.content[0].text.contains("tag"));
    for bad in [
        json!({ "tag": 5 }),
        json!({ "tag": "a", "limit": 99 }),
        json!({ "tag": "a", "nope": 1 }),
    ] {
        let r = call_any_tool(&db, name, &bad, &opts);
        assert_eq!(r.is_error, Some(true), "{bad}");
        assert!(r.content[0].text.contains("Invalid arguments"), "{bad}");
    }
    assert!(
        f.calls.borrow().is_empty(),
        "the plugin ran with invalid arguments"
    );

    // a valid call reaches the plugin with its own tool name and the arguments
    let ok = call_any_tool(&db, name, &json!({ "tag": "lung", "limit": 3 }), &opts);
    assert_ne!(ok.is_error, Some(true));
    assert_eq!(
        *f.calls.borrow(),
        vec![(
            "mcp-tools@zinc.example".to_owned(),
            "count_tagged".to_owned(),
            json!({ "tag": "lung", "limit": 3 })
        )]
    );
}

#[test]
fn plugin_failures_including_a_timeout_reported_by_the_host_are_tool_errors_naming_the_plugin() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let f = Fake::new();
    let opts = opts_for(&f);
    let add = |args: Value| call_any_tool(&db, "mcp-tools__add_tag", &args, &opts);

    f.set_reply(|_, _| Err(CoreError::InvalidInput("not-found: no such item".into())));
    let a = add(json!({ "key": "AAAAAAA1" }));
    assert_eq!(a.is_error, Some(true));
    assert!(
        a.content[0].text.contains("no such item"),
        "{}",
        a.content[0].text
    );
    assert!(
        a.content[0].text.contains("MCP Tools"),
        "{}",
        a.content[0].text
    );

    f.set_reply(|_, _| Err(CoreError::Io("plugin trapped".into())));
    let b = add(json!({ "key": "AAAAAAA1" }));
    assert_eq!(b.is_error, Some(true));
    assert!(
        b.content[0].text.contains("plugin trapped"),
        "{}",
        b.content[0].text
    );

    // the host enforces the call timeout (this layer is synchronous) and reports it as an error
    f.set_reply(|_, _| Err(CoreError::Io("call timed out after 50 ms".into())));
    let t = add(json!({ "key": "AAAAAAA1" }));
    assert_eq!(t.is_error, Some(true));
    assert!(
        t.content[0].text.contains("timed out"),
        "{}",
        t.content[0].text
    );
    assert_eq!(f.calls.borrow().len(), 3);
}

#[test]
fn a_provider_that_fails_to_list_leaves_library_tools_listed_and_working() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let f = Fake::new();
    f.fail_list.set(true);
    let opts = opts_for(&f);
    assert_eq!(list_all_tools(&opts).len(), BUILTIN_COUNT);
    let r = call_any_tool(&db, "list_collections", &json!({}), &opts);
    assert_ne!(r.is_error, Some(true));
}

#[test]
fn library_tools_still_work_and_an_unknown_tool_is_an_error() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    db.execute(
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES('COLLAAA1', 'Radiology', NULL, 1), ('COLLAAA2', 'Sub', 'COLLAAA1', 1)",
        &[],
    )
    .unwrap();
    let f = Fake::new();
    let opts = opts_for(&f);
    let r = call_any_tool(&db, "list_collections", &json!({}), &opts);
    assert_ne!(r.is_error, Some(true));
    let parsed: Value = serde_json::from_str(&r.content[0].text).unwrap();
    assert!(parsed["total"].as_i64().unwrap() >= 2);

    let unknown = call_any_tool(&db, "nothing__here", &json!({}), &opts);
    assert_eq!(unknown.is_error, Some(true));
    assert!(unknown.content[0].text.contains("not found"));
    assert!(f.calls.borrow().is_empty());
}

// ---------------------------------------------------------------- schema cache

fn unique_schema(prop: &str) -> Value {
    json!({
        "type": "object",
        "properties": { (prop): { "type": "string", "minLength": 2 } },
        "required": [prop]
    })
}

#[test]
fn equal_schemas_given_as_different_objects_are_compiled_once_and_still_validate() {
    let prop = "parity_cache_only_property_a1";
    let a = unique_schema(prop);
    let b = unique_schema(prop);
    let key = serde_json::to_string(&a).unwrap();
    assert_eq!(serde_json::to_string(&b).unwrap(), key);
    let entries_for_key = || {
        cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .order
            .iter()
            .filter(|k| **k == key)
            .count()
    };
    assert_eq!(entries_for_key(), 0, "the schema must start uncached");

    assert_eq!(validate_args(&a, &json!({ (prop): "ok" })), None);
    assert!(validate_args(&b, &json!({})).is_some());
    assert!(validate_args(&b, &json!({ (prop): "x" })).is_some());
    assert_eq!(validate_args(&b, &json!({ (prop): "okay" })), None);
    assert_eq!(validate_args(&a, &json!({ (prop): "okay" })), None);

    // however often either copy was used, there is one compiled entry for the content
    assert_eq!(entries_for_key(), 1);
    assert!(cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map
        .contains_key(&key));
}

#[test]
fn a_schema_that_is_not_valid_json_schema_is_reported_not_trusted() {
    let bad = json!({ "type": "object", "properties": { "x": { "type": "no-such-type" } } });
    let msg = validate_args(&bad, &json!({})).expect("invalid schema is an error");
    assert!(msg.contains("not valid JSON Schema"), "{msg}");
    assert!(check_schema(&bad).is_some());
    assert!(check_schema(&json!({ "type": "object" })).is_none());
}
