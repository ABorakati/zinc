//! Streamable HTTP endpoint (`/mcp`) and MCP JSON-RPC 2.0 dispatcher
//! (`core/src/mcp/http.ts`).
//!
//! Stateless: each request runs over `&dyn SqlBackend` with zero session state,
//! returning JSON responses. Pure Rust and `wasm32-unknown-unknown` compatible.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use zn_base::http::header;
use crate::mcp::tools::{
    McpOptions, SERVER_INSTRUCTIONS, SERVER_NAME, SERVER_VERSION, call_any_tool, list_all_tools,
};
use zn_base::traits::SqlBackend;
use zn_base::types::{ApiRequest, ApiResponse};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

fn is_loopback_name(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]" | "::1"
    )
}

fn hostname_of_host_header(host_header: &str) -> &str {
    if host_header.starts_with('[') {
        if let Some(end) = host_header.find(']') {
            &host_header[..=end]
        } else {
            host_header
        }
    } else {
        host_header.split(':').next().unwrap_or("")
    }
}

/// Parse `(host_with_optional_port, hostname)` from an Origin URL string, matching WHATWG `new URL(origin)`.
fn parse_origin_host(origin: &str) -> Option<(String, String)> {
    let (scheme, rest) = origin.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
    {
        return None;
    }
    let scheme_lower = scheme.to_ascii_lowercase();
    if !matches!(scheme_lower.as_str(), "http" | "https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (hostname, port_opt) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host_part = &authority[..=close];
        let after = &authority[close + 1..];
        let port = if after.is_empty() {
            None
        } else {
            let p = after.strip_prefix(':')?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse::<u16>().ok()?;
            Some(p)
        };
        (host_part.to_ascii_lowercase(), port)
    } else if let Some((h, p)) = authority.split_once(':') {
        if h.is_empty() || p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        p.parse::<u16>().ok()?;
        (h.to_ascii_lowercase(), Some(p))
    } else {
        (authority.to_ascii_lowercase(), None)
    };

    let is_default_port = matches!(
        (scheme_lower.as_str(), port_opt),
        ("http", Some("80")) | ("https", Some("443"))
    );
    let host_normalized = match port_opt {
        Some(p) if !is_default_port => format!("{hostname}:{p}"),
        _ => hostname.clone(),
    };
    Some((host_normalized, hostname))
}

fn json_api_response(status: u16, body: &Value) -> ApiResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_owned(), "application/json".to_owned());
    ApiResponse {
        status,
        headers,
        body: serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec()),
    }
}

fn reject(status: u16, message: &str) -> ApiResponse {
    json_api_response(
        status,
        &json!({
            "jsonrpc": "2.0",
            "error": { "code": -32000, "message": message },
            "id": null
        }),
    )
}

/// DNS-rebinding and CSRF guard matching `checkRequestOrigin` in `core/src/mcp/http.ts`.
pub fn check_request_origin(req: &ApiRequest) -> Option<ApiResponse> {
    if let Some(host) = header(req, "host")
        && !is_loopback_name(hostname_of_host_header(host))
    {
        return Some(reject(403, "forbidden host"));
    }
    if let Some(origin) = header(req, "origin") {
        let Some((origin_host, origin_hostname)) = parse_origin_host(origin) else {
            return Some(reject(403, "forbidden origin"));
        };
        let bracketed = format!("[{origin_hostname}]");
        if !is_loopback_name(&origin_hostname) && !is_loopback_name(&bracketed) {
            return Some(reject(403, "forbidden origin"));
        }
        if let Some(host) = header(req, "host")
            && !origin_host.eq_ignore_ascii_case(host)
        {
            return Some(reject(403, "cross-origin requests are not allowed"));
        }
    }
    None
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "error": { "code": code, "message": message.into() },
        "id": id
    })
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "result": result,
        "id": id
    })
}

fn dispatch_single_message(db: &dyn SqlBackend, opts: &McpOptions<'_>, msg: &Value) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(jsonrpc_error(Value::Null, -32600, "Invalid Request"));
    };
    let id_opt = obj.get("id").cloned();
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return id_opt.map(|id| jsonrpc_error(id, -32600, "Invalid Request"))
            .or_else(|| Some(jsonrpc_error(Value::Null, -32600, "Invalid Request")));
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(
            id_opt.unwrap_or(Value::Null),
            -32600,
            "Invalid Request",
        ));
    };

    // Notifications have no `id` field.
    let Some(id) = id_opt else {
        return None;
    };

    let params = obj.get("params");
    match method {
        "initialize" => {
            let requested = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str);
            let proto = requested
                .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            Some(jsonrpc_result(
                id,
                json!({
                    "protocolVersion": proto,
                    "capabilities": {
                        "tools": { "listChanged": true }
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION
                    },
                    "instructions": SERVER_INSTRUCTIONS
                }),
            ))
        }
        "ping" => Some(jsonrpc_result(id, json!({}))),
        "tools/list" => {
            let tools = list_all_tools(opts);
            Some(jsonrpc_result(id, json!({ "tools": tools })))
        }
        "tools/call" => {
            let Some(p_obj) = params.and_then(Value::as_object) else {
                return Some(jsonrpc_error(id, -32602, "Invalid params: missing object"));
            };
            let Some(tool_name) = p_obj.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_error(
                    id,
                    -32602,
                    "Invalid params: missing tool name",
                ));
            };
            let empty_args = Value::Object(Default::default());
            let args = p_obj.get("arguments").unwrap_or(&empty_args);
            let res = call_any_tool(db, tool_name, args, opts);
            match serde_json::to_value(res) {
                Ok(v) => Some(jsonrpc_result(id, v)),
                Err(e) => Some(jsonrpc_error(id, -32603, e.to_string())),
            }
        }
        _ => Some(jsonrpc_error(id, -32601, format!("Method not found: {method}"))),
    }
}

/// Maximum number of messages accepted in one JSON-RPC batch.
const MAX_BATCH_LEN: usize = 100;

/// Dispatch a parsed JSON-RPC 2.0 message (object or batch array).
/// Returns `None` if all messages were notifications (no responses to send).
pub fn dispatch_jsonrpc_value(
    db: &dyn SqlBackend,
    opts: &McpOptions<'_>,
    payload: &Value,
) -> Option<Value> {
    match payload {
        Value::Array(items) => {
            if items.is_empty() {
                return Some(jsonrpc_error(Value::Null, -32600, "Invalid Request"));
            }
            if items.len() > MAX_BATCH_LEN {
                return Some(jsonrpc_error(
                    Value::Null,
                    -32600,
                    format!("Invalid Request: batch exceeds {MAX_BATCH_LEN} messages"),
                ));
            }
            let responses: Vec<Value> = items
                .iter()
                .filter_map(|m| dispatch_single_message(db, opts, m))
                .collect();
            if responses.is_empty() {
                None
            } else {
                Some(Value::Array(responses))
            }
        }
        other => dispatch_single_message(db, opts, other),
    }
}

/// Dispatch one UTF-8 JSON-RPC 2.0 payload string; returns `None` for notifications or whitespace-only input.
pub fn dispatch_jsonrpc_str(
    db: &dyn SqlBackend,
    opts: &McpOptions<'_>,
    raw: &str,
) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|_| {
        serde_json::to_string(&jsonrpc_error(Value::Null, -32700, "Parse error"))
            .unwrap_or_default()
    })?;
    Ok(dispatch_jsonrpc_value(db, opts, &val)
        .map(|resp| serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_owned())))
}

/// Handle a `/mcp` Streamable HTTP request with explicit [`McpOptions`].
pub fn handle_mcp_with(
    db: &dyn SqlBackend,
    req: &ApiRequest,
    opts: &McpOptions<'_>,
) -> Option<ApiResponse> {
    if req.path != "/mcp" {
        return None;
    }
    if let Some(denied) = check_request_origin(req) {
        return Some(denied);
    }
    if !req.method.eq_ignore_ascii_case("POST") {
        let mut headers = BTreeMap::new();
        headers.insert("allow".to_owned(), "POST".to_owned());
        return Some(ApiResponse {
            status: 405,
            headers,
            body: Vec::new(),
        });
    }
    let body_bytes = req.body.as_deref().unwrap_or(&[]);
    let Ok(val) = serde_json::from_slice::<Value>(body_bytes) else {
        return Some(json_api_response(
            400,
            &jsonrpc_error(Value::Null, -32700, "Parse error"),
        ));
    };
    match dispatch_jsonrpc_value(db, opts, &val) {
        Some(resp) => Some(json_api_response(200, &resp)),
        None => Some(ApiResponse {
            status: 202,
            headers: BTreeMap::new(),
            body: Vec::new(),
        }),
    }
}

/// Handle a `/mcp` Streamable HTTP request using the global plugin tool provider.
pub fn handle_mcp(db: &dyn SqlBackend, req: &ApiRequest) -> Option<ApiResponse> {
    handle_mcp_with(db, req, &McpOptions::with_global_plugins())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod parity_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_base::error::CoreResult;
    use crate::mcp::plugin_tools::{
        PluginTool, PluginToolAnnotations, PluginToolProvider, PluginToolSource,
        set_plugin_tool_provider,
    };
    use serde_json::Map;
    use std::sync::Arc;

    fn rpc_req(body: Value, extra_headers: &[(&str, &str)]) -> ApiRequest {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".into(), "application/json".into());
        headers.insert(
            "accept".into(),
            "application/json, text/event-stream".into(),
        );
        headers.insert("host".into(), "127.0.0.1:23120".into());
        for (k, v) in extra_headers {
            headers.insert(k.to_ascii_lowercase(), (*v).to_owned());
        }
        ApiRequest {
            method: "POST".into(),
            path: "/mcp".into(),
            query: BTreeMap::new(),
            headers,
            body: Some(serde_json::to_vec(&body).unwrap()),
        }
    }

    #[test]
    fn oversized_batch_is_rejected() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let batch: Vec<Value> = (0..=MAX_BATCH_LEN)
            .map(|i| json!({ "jsonrpc": "2.0", "id": i, "method": "ping" }))
            .collect();
        let resp = handle_mcp(&db, &rpc_req(Value::Array(batch), &[])).unwrap();
        let v: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["error"]["code"], -32600);
    }

    #[test]
    fn initialize_tools_list_and_call() {
        let _provider_lock = crate::mcp::plugin_tools::global_provider_test_lock();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let init = handle_mcp(
            &db,
            &rpc_req(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": { "name": "t", "version": "0" }
                    }
                }),
                &[],
            ),
        )
        .unwrap();
        assert_eq!(init.status, 200);
        let init_json: Value = serde_json::from_slice(&init.body).unwrap();
        assert_eq!(init_json["result"]["serverInfo"]["name"], "zotero-next");

        let list = handle_mcp(
            &db,
            &rpc_req(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }), &[]),
        )
        .unwrap();
        let list_json: Value = serde_json::from_slice(&list.body).unwrap();
        assert_eq!(
            list_json["result"]["tools"].as_array().unwrap().len(),
            crate::mcp::tools::BUILTIN_TOOL_NAMES.len()
        );

        let call = handle_mcp(
            &db,
            &rpc_req(
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": { "name": "list_collections", "arguments": {} }
                }),
                &[],
            ),
        )
        .unwrap();
        let call_json: Value = serde_json::from_slice(&call.body).unwrap();
        let text = call_json["result"]["content"][0]["text"].as_str().unwrap();
        let inner: Value = serde_json::from_str(text).unwrap();
        assert_eq!(inner["total"], 0);
    }

    #[test]
    fn rejects_foreign_and_cross_origin_requests() {
        let _provider_lock = crate::mcp::plugin_tools::global_provider_test_lock();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let ping = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/list" });

        let evil = handle_mcp(&db, &rpc_req(ping.clone(), &[("Origin", "http://evil.example")])).unwrap();
        assert_eq!(evil.status, 403);

        let other_port = handle_mcp(
            &db,
            &rpc_req(ping.clone(), &[("Origin", "http://127.0.0.1:9999")]),
        )
        .unwrap();
        assert_eq!(other_port.status, 403);

        let rebind = handle_mcp(&db, &rpc_req(ping.clone(), &[("Host", "evil.example")])).unwrap();
        assert_eq!(rebind.status, 403);

        let same = handle_mcp(
            &db,
            &rpc_req(ping, &[("Origin", "http://127.0.0.1:23120")]),
        )
        .unwrap();
        assert_eq!(same.status, 200);
    }

    #[test]
    fn other_methods_and_paths() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let get_res = handle_mcp(
            &db,
            &ApiRequest {
                method: "GET".into(),
                path: "/mcp".into(),
                query: BTreeMap::new(),
                headers: BTreeMap::from([("host".into(), "127.0.0.1:23120".into())]),
                body: None,
            },
        )
        .unwrap();
        assert_eq!(get_res.status, 405);
        assert_eq!(get_res.headers.get("allow").map(String::as_str), Some("POST"));

        let api = handle_mcp(
            &db,
            &ApiRequest {
                method: "GET".into(),
                path: "/api/items".into(),
                query: BTreeMap::new(),
                headers: BTreeMap::new(),
                body: None,
            },
        );
        assert!(api.is_none());
    }

    #[test]
    fn global_plugin_provider_appears_and_clears() {
        let _provider_lock = crate::mcp::plugin_tools::global_provider_test_lock();
        struct GlobalProv;
        impl PluginToolProvider for GlobalProv {
            fn list(&self) -> CoreResult<Vec<PluginToolSource>> {
                Ok(vec![PluginToolSource {
                    id: "mcp-tools@zinc.example".into(),
                    name: "MCP Tools".into(),
                    tools: vec![PluginTool {
                        name: "count_tagged".into(),
                        description: "Count.".into(),
                        input_schema: json!({
                            "type": "object",
                            "properties": { "tag": { "type": "string" } },
                            "required": ["tag"]
                        }),
                        output_schema: None,
                        annotations: Some(PluginToolAnnotations {
                            read_only: Some(true),
                            destructive: None,
                            idempotent: None,
                        }),
                    }],
                }])
            }
            fn call(&self, _plugin: &str, tool: &str, args: &Map<String, Value>) -> CoreResult<String> {
                Ok(json!({ "tool": tool, "args": args }).to_string())
            }
        }

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        set_plugin_tool_provider(None);
        let list_before: Value = serde_json::from_slice(
            &handle_mcp(&db, &rpc_req(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }), &[]))
                .unwrap()
                .body,
        )
        .unwrap();
        assert_eq!(
            list_before["result"]["tools"].as_array().unwrap().len(),
            crate::mcp::tools::BUILTIN_TOOL_NAMES.len()
        );

        set_plugin_tool_provider(Some(Arc::new(GlobalProv)));
        let list_with: Value = serde_json::from_slice(
            &handle_mcp(&db, &rpc_req(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }), &[]))
                .unwrap()
                .body,
        )
        .unwrap();
        assert_eq!(
            list_with["result"]["tools"].as_array().unwrap().len(),
            crate::mcp::tools::BUILTIN_TOOL_NAMES.len() + 1
        );

        let call_res: Value = serde_json::from_slice(
            &handle_mcp(
                &db,
                &rpc_req(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": { "name": "mcp-tools__count_tagged", "arguments": { "tag": "x" } }
                    }),
                    &[],
                ),
            )
            .unwrap()
            .body,
        )
        .unwrap();
        let inner: Value = serde_json::from_str(
            call_res["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(inner["tool"], "count_tagged");

        set_plugin_tool_provider(None);
        let list_after: Value = serde_json::from_slice(
            &handle_mcp(&db, &rpc_req(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }), &[]))
                .unwrap()
                .body,
        )
        .unwrap();
        assert_eq!(
            list_after["result"]["tools"].as_array().unwrap().len(),
            crate::mcp::tools::BUILTIN_TOOL_NAMES.len()
        );
    }
}
