//! Parity tests for `core/test/mcp/stdio.test.ts`: the stdio server opens the library file itself, lists its
//! tools and answers a call. The spawned process is the host application's job; here the same steps
//! `run_stdio_db_with` takes (open the file, turn on WAL, serve lines) run in process against a library on disk.

use super::*;
use serde_json::{json, Map, Value};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use zn_db::db::items::create_item;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::search::fts::rebuild_search_index;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_library_file_is_opened_directly_and_serves_tool_list_and_search_over_the_lines() {
    let dir = TempDir::new("zn-mcp-stdio");
    let path = dir.0.join("lib.sqlite").to_string_lossy().into_owned();
    {
        let db = RusqliteBackend::open_library(&path).unwrap();
        let mut item = Map::new();
        item.insert("itemType".into(), json!("journalArticle"));
        item.insert("title".into(), json!("Zebra migration study"));
        create_item(&db, &item, None, Default::default()).unwrap();
        rebuild_search_index(&db).unwrap();
    }

    // what run_stdio_db_with does before it serves stdin
    assert!(std::path::Path::new(&path).exists());
    let db = RusqliteBackend::open_library(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode = WAL;").unwrap();

    let input = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "search_library", "arguments": { "query": "zebra" } }
        })
        .to_string(),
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
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0]["result"]["tools"].as_array().unwrap().len(),
        crate::mcp::tools::BUILTIN_TOOL_NAMES.len()
    );
    let body: Value =
        serde_json::from_str(lines[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["total"], 1);
}

#[test]
fn a_library_file_that_does_not_exist_is_refused_and_not_created() {
    let dir = TempDir::new("zn-mcp-stdio-missing");
    let path = dir.0.join("missing.sqlite").to_string_lossy().into_owned();
    let err = run_stdio_db(&path).unwrap_err();
    assert!(err.to_string().contains("database not found"), "{err}");
    assert!(!std::path::Path::new(&path).exists());
}
