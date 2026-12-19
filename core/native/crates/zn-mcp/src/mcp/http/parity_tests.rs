//! Parity tests for the HTTP rows of `core/test/mcp/mcp.test.ts` and the provider-change row of
//! `core/test/mcp/plugin-tools.test.ts`. The endpoint is stateless, so a changed tool list is announced
//! by the next `tools/list` answer (the server advertises `tools.listChanged`).

use super::*;
use crate::mcp::plugin_tools::{PluginTool, PluginToolProvider, PluginToolSource};
use serde_json::Map;
use std::cell::RefCell;
use zn_base::error::CoreResult;
use zn_db::db::rusqlite_backend::RusqliteBackend;

fn rpc_req(body: Value) -> ApiRequest {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    headers.insert(
        "accept".into(),
        "application/json, text/event-stream".into(),
    );
    headers.insert("host".into(), "127.0.0.1:23120".into());
    ApiRequest {
        method: "POST".into(),
        path: "/mcp".into(),
        query: BTreeMap::new(),
        headers,
        body: Some(serde_json::to_vec(&body).unwrap()),
    }
}

fn answer(db: &RusqliteBackend, opts: &McpOptions<'_>, body: Value) -> Value {
    let res = handle_mcp_with(db, &rpc_req(body), opts).unwrap();
    assert_eq!(res.status, 200);
    serde_json::from_slice(&res.body).unwrap()
}

fn library_with_two_collections() -> RusqliteBackend {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    db.execute(
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES('COLLAAA1', 'Radiology', NULL, 1), ('COLLAAA2', 'Sub', 'COLLAAA1', 1)",
        &[],
    )
    .unwrap();
    db
}

#[test]
fn initialize_negotiates_the_protocol_version_and_advertises_list_changed() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let opts = McpOptions::default();
    let init = |version: &str| {
        answer(
            &db,
            &opts,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": version,
                    "capabilities": {},
                    "clientInfo": { "name": "t", "version": "0" }
                }
            }),
        )
    };
    let current = init("2025-06-18");
    assert_eq!(current["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(current["result"]["serverInfo"]["name"], "zotero-next");
    assert_eq!(
        current["result"]["capabilities"]["tools"]["listChanged"],
        true
    );
    assert!(!current["result"]["instructions"]
        .as_str()
        .unwrap()
        .is_empty());

    assert_eq!(
        init("2024-11-05")["result"]["protocolVersion"],
        "2024-11-05"
    );
    // a version the server does not know is answered with its own latest one
    assert_eq!(
        init("1999-01-01")["result"]["protocolVersion"],
        "2025-06-18"
    );
}

#[test]
fn tools_list_and_tools_call_run_against_the_library_that_was_passed_in() {
    let db = library_with_two_collections();
    let opts = McpOptions::default();

    let list = answer(
        &db,
        &opts,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    );
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), crate::mcp::tools::BUILTIN_TOOL_NAMES.len());
    assert!(names.contains(&"list_collections"));

    let call = answer(
        &db,
        &opts,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "list_collections", "arguments": {} }
        }),
    );
    let text = call["result"]["content"][0]["text"].as_str().unwrap();
    let inner: Value = serde_json::from_str(text).unwrap();
    assert!(inner["total"].as_i64().unwrap() >= 2);
    assert_eq!(inner["collections"][0]["key"], "COLLAAA1");
}

struct SwitchableProvider {
    sources: RefCell<Vec<PluginToolSource>>,
}

impl PluginToolProvider for SwitchableProvider {
    fn list(&self) -> CoreResult<Vec<PluginToolSource>> {
        Ok(self.sources.borrow().clone())
    }

    fn call(&self, _plugin: &str, tool: &str, args: &Map<String, Value>) -> CoreResult<String> {
        Ok(json!({ "tool": tool, "args": args }).to_string())
    }
}

#[test]
fn a_provider_that_changes_between_requests_changes_the_next_tools_list_and_call() {
    let db = RusqliteBackend::open_library(":memory:").unwrap();
    let provider = SwitchableProvider {
        sources: RefCell::new(vec![PluginToolSource {
            id: "mcp-tools@zinc.example".into(),
            name: "MCP Tools".into(),
            tools: vec![PluginTool {
                name: "count_tagged".into(),
                description: "Count items with a tag.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "tag": { "type": "string" } },
                    "required": ["tag"]
                }),
                output_schema: None,
                annotations: None,
            }],
        }]),
    };
    let opts = McpOptions {
        plugin_tools: Some(&provider),
        ..Default::default()
    };
    let tools_len = |opts: &McpOptions<'_>| {
        answer(
            &db,
            opts,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )["result"]["tools"]
            .as_array()
            .unwrap()
            .len()
    };
    let call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "mcp-tools__count_tagged", "arguments": { "tag": "x" } }
    });

    assert_eq!(
        tools_len(&opts),
        crate::mcp::tools::BUILTIN_TOOL_NAMES.len() + 1
    );
    let ok = answer(&db, &opts, call.clone());
    let body: Value =
        serde_json::from_str(ok["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["tool"], "count_tagged");

    // the plugin is switched off: the very next list drops its tool and a call to it fails
    provider.sources.borrow_mut().clear();
    assert_eq!(tools_len(&opts), crate::mcp::tools::BUILTIN_TOOL_NAMES.len());
    let gone = answer(&db, &opts, call);
    assert_eq!(gone["result"]["isError"], true);
}
