//! MCP over newline-delimited JSON-RPC stdio (`core/scripts/mcp-stdio.ts`).
//!
//! Line framing and reader/writer loop are pure Rust (`wasm32-unknown-unknown` clean);
//! process `stdin`/`stdout` and SQLite file opening are gated to non-wasm32 targets.

use std::io::{BufRead, Write};

use crate::mcp::http::dispatch_jsonrpc_str;
#[cfg(not(target_arch = "wasm32"))]
use crate::mcp::tools::BibliographyFormatter;
use crate::mcp::tools::McpOptions;
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::SqlBackend;

/// Process one newline-delimited JSON-RPC message.
/// Returns `None` for blank lines or JSON-RPC notifications, or `Some(json_line)` for replies/errors.
pub fn process_line(db: &dyn SqlBackend, opts: &McpOptions<'_>, line: &str) -> Option<String> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    match dispatch_jsonrpc_str(db, opts, trimmed) {
        Ok(resp) => resp,
        Err(err_json) => Some(err_json),
    }
}

/// Serve MCP JSON-RPC requests over any `BufRead` / `Write` pair until EOF.
pub fn serve_reader_writer<R: BufRead, W: Write>(
    db: &dyn SqlBackend,
    opts: &McpOptions<'_>,
    mut reader: R,
    mut writer: W,
) -> CoreResult<()> {
    let mut buf = String::new();
    loop {
        buf.clear();
        let n = reader
            .read_line(&mut buf)
            .map_err(|e| CoreError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        if let Some(reply) = process_line(db, opts, &buf) {
            writer
                .write_all(reply.as_bytes())
                .map_err(|e| CoreError::Io(e.to_string()))?;
            writer
                .write_all(b"\n")
                .map_err(|e| CoreError::Io(e.to_string()))?;
            writer.flush().map_err(|e| CoreError::Io(e.to_string()))?;
        }
    }
    Ok(())
}

/// Run the stdio MCP server loop on `std::io::stdin` / `std::io::stdout`.
#[cfg(not(target_arch = "wasm32"))]
pub fn serve_stdio(db: &dyn SqlBackend, opts: &McpOptions<'_>) -> CoreResult<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    serve_reader_writer(db, opts, stdin.lock(), stdout.lock())
}

/// Open a SQLite library file (with WAL enabled) and serve MCP over stdio (no plugin tools).
#[cfg(not(target_arch = "wasm32"))]
pub fn run_stdio_db(db_path: &str) -> CoreResult<()> {
    run_stdio_db_with(db_path, None)
}

/// Open a SQLite library file (with WAL enabled) and serve MCP over stdio with an optional
/// bibliography formatter (no plugin tools).
#[cfg(not(target_arch = "wasm32"))]
pub fn run_stdio_db_with(
    db_path: &str,
    cite: Option<&dyn BibliographyFormatter>,
) -> CoreResult<()> {
    let opts = McpOptions {
        cite,
        ..Default::default()
    };
    run_stdio_db_with_options(db_path, &opts)
}

/// Open a SQLite library file (with WAL enabled) and serve MCP over stdio with explicit
/// [`McpOptions`] (bibliography formatter, plugin tools, filesystem/base directory hooks).
#[cfg(not(target_arch = "wasm32"))]
pub fn run_stdio_db_with_options(db_path: &str, opts: &McpOptions<'_>) -> CoreResult<()> {
    run_db_with_reader(db_path, opts, std::io::stdin().lock())
}

/// Like [`run_stdio_db_with_options`], with the requests from `reader`: the caller ends the server
/// by ending the input, which never cuts off a request that is being worked on.
#[cfg(not(target_arch = "wasm32"))]
pub fn run_db_with_reader(
    db_path: &str,
    opts: &McpOptions<'_>,
    reader: impl BufRead,
) -> CoreResult<()> {
    if !std::path::Path::new(db_path).exists() {
        return Err(CoreError::InvalidInput(format!(
            "database not found: {db_path}"
        )));
    }
    let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(db_path)?;
    db.execute_batch("PRAGMA journal_mode = WAL;")?;
    serve_reader_writer(&db, opts, reader, std::io::stdout().lock())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod parity_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use serde_json::{json, Map, Value};
    use std::io::Cursor;
    use zn_db::db::items::create_item;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use zn_search::search::fts::rebuild_search_index;

    #[test]
    fn stdio_loop_handles_init_notification_tools_and_malformed_lines() {
        let _provider_lock = crate::mcp::plugin_tools::global_provider_test_lock();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut item = Map::new();
        item.insert("itemType".into(), json!("journalArticle"));
        item.insert("title".into(), json!("Zebra migration study"));
        create_item(&db, &item, None, Default::default()).unwrap();
        rebuild_search_index(&db).unwrap();

        let input = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }).to_string(),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
            "".to_string(),
            "{not valid json".to_string(),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string(),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "search_library", "arguments": { "query": "zebra" } } }).to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        serve_reader_writer(
            &db,
            &McpOptions::default(),
            Cursor::new(input.as_bytes()),
            &mut out,
        )
        .unwrap();

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // Notification and blank line produce no output -> 4 responses
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "zotero-next");
        assert_eq!(lines[1]["error"]["code"], -32700);
        assert_eq!(lines[2]["id"], 2);
        assert_eq!(
            lines[2]["result"]["tools"].as_array().unwrap().len(),
            crate::mcp::tools::BUILTIN_TOOL_NAMES.len()
        );
        assert_eq!(lines[3]["id"], 3);
        let search_body: Value =
            serde_json::from_str(lines[3]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(search_body["total"], 1);
    }

    struct EchoFormatter;

    impl BibliographyFormatter for EchoFormatter {
        fn format(
            &self,
            _db: &dyn SqlBackend,
            req: &crate::mcp::tools::BibliographyRequest,
        ) -> CoreResult<String> {
            Ok(format!(
                "{}:{}:{}:{}",
                req.style.as_deref().unwrap_or("default"),
                req.mode.as_deref().unwrap_or("bibliography"),
                req.format,
                req.keys.join(",")
            ))
        }
    }

    #[test]
    fn stdio_loop_dispatches_format_bibliography_to_formatter() {
        let _provider_lock = crate::mcp::plugin_tools::global_provider_test_lock();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let formatter = EchoFormatter;
        let opts = McpOptions {
            cite: Some(&formatter),
            ..Default::default()
        };
        let input = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "format_bibliography",
                "arguments": {
                    "keys": ["ITEM0001", "ITEM0002"],
                    "style": "apa",
                    "format": "text",
                    "mode": "citation"
                }
            }
        })
        .to_string()
            + "\n";

        let mut out = Vec::new();
        serve_reader_writer(&db, &opts, Cursor::new(input.as_bytes()), &mut out).unwrap();

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["id"], 7);
        assert!(lines[0]["result"]["isError"].is_null());
        assert_eq!(
            lines[0]["result"]["content"][0]["text"],
            "apa:citation:text:ITEM0001,ITEM0002"
        );
    }

    struct StaticPluginProvider;

    impl crate::mcp::plugin_tools::PluginToolProvider for StaticPluginProvider {
        fn list(&self) -> CoreResult<Vec<crate::mcp::plugin_tools::PluginToolSource>> {
            Ok(vec![crate::mcp::plugin_tools::PluginToolSource {
                id: "demo-plugin@zinc.example".into(),
                name: "Demo Plugin".into(),
                tools: vec![crate::mcp::plugin_tools::PluginTool {
                    name: "ping_plugin".into(),
                    description: "Ping plugin over stdio".into(),
                    input_schema: json!({ "type": "object", "properties": {} }),
                    output_schema: None,
                    annotations: None,
                }],
            }])
        }

        fn call(
            &self,
            plugin: &str,
            tool: &str,
            _args: &Map<String, Value>,
        ) -> CoreResult<String> {
            Ok(format!("pong:{plugin}:{tool}"))
        }
    }

    #[test]
    fn stdio_loop_exposes_cite_and_plugin_tools_together() {
        let _provider_lock = crate::mcp::plugin_tools::global_provider_test_lock();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let formatter = EchoFormatter;
        let plugins = StaticPluginProvider;
        let opts = McpOptions {
            cite: Some(&formatter),
            plugin_tools: Some(&plugins),
            use_global_plugin_tools: false,
            ..Default::default()
        };
        let input = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "demo-plugin__ping_plugin",
                    "arguments": {}
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let mut out = Vec::new();
        serve_reader_writer(&db, &opts, Cursor::new(input.as_bytes()), &mut out).unwrap();

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        let tools = lines[0]["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "format_bibliography"));
        assert!(tools.iter().any(|t| t["name"] == "format_document"));
        assert!(tools.iter().any(|t| t["name"] == "demo-plugin__ping_plugin"));
        assert!(lines[1]["result"]["isError"].is_null());
        assert_eq!(
            lines[1]["result"]["content"][0]["text"],
            "pong:demo-plugin@zinc.example:ping_plugin"
        );
    }
}
