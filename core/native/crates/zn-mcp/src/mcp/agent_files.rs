//! Files in which assistants keep what they learned: `AGENTS.md` and `AGENTS-<name>.md`, on a paper or directly in a
//! collection. They are normal attachments. Assistants edit them on the disk with their own tools.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_db::db::attachments::{
    FILE_NAME_COLUMN, agent_file_name, is_agent_file, resolve_stored_path_with_base, row_file_name,
};
use zn_db::files::storage::{USER_LIBRARY, assert_files_writable};

use crate::mcp::tools::{
    MAX_TEXT_CHARS, McpOptions, ToolDef, ToolResult, check_file_exists, effective_base_dir, write_hints,
};

const MAX_NAME_CHARS: usize = 60;

/// The folder in which Zinc keeps the files of the open library, `None` for an in-memory one.
fn storage_dir(db: &dyn SqlBackend) -> Option<PathBuf> {
    let file = zn_ops::import::main_db_file(db)?;
    Some(Path::new(&file).parent()?.join("storage"))
}

/// What an assistant may do with an agent file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// It belongs to a group whose files the user may only read: a change would never reach the group.
    ReadOnly,
    /// It belongs to a group: everyone there gets a change. With the title of the file.
    Shared(String),
    /// It belongs to the user alone.
    Full,
}

/// What an assistant may do with the file at `path`, `None` when it is not an agent file of the library that Zinc
/// keeps in its storage. A link counts as its target.
pub fn access(db: &dyn SqlBackend, path: &Path) -> CoreResult<Option<Access>> {
    let (Some(Ok(storage)), Ok(path)) = (storage_dir(db).map(|dir| dir.canonicalize()), path.canonicalize()) else {
        return Ok(None);
    };
    let is_agent = path.file_name().and_then(|n| n.to_str()).is_some_and(is_agent_file);
    // The folder has the key of the attachment as its name.
    let Some(folder) = path.parent().filter(|folder| is_agent && folder.parent() == Some(storage.as_path())) else {
        return Ok(None);
    };
    let key = folder.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let row = attachment(db, key)?.filter(|row| is_agent_file(row_file_name(row)));
    Ok(row.map(|row| {
        if check_writable(db, &row).is_err() {
            Access::ReadOnly
        } else if library_of(&row) != USER_LIBRARY {
            Access::Shared(row.get_str("title").unwrap_or_default().to_owned())
        } else {
            Access::Full
        }
    }))
}

pub fn tool_defs() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "create_agent_file".into(),
            title: Some("Create AI notes".into()),
            description: concat!(
                "Create a Markdown file in a collection or on a paper, where you can keep what you learned for later conversations. ",
                "Pass its first text. If the file is already there, Zinc does not overwrite it. ",
                "To change a file, edit it at its path with your own file tools, then call agent_file_changed. ",
                "Do not change a file with \"readOnly\": true."
            )
            .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "collectionKey": { "type": "string", "description": "Collection for the file. Pass this or itemKey" },
                    "itemKey": { "type": "string", "description": "Paper for the file. Pass this or collectionKey" },
                    "name": { "type": "string", "maxLength": MAX_NAME_CHARS, "description": "For a further file, letters, digits, - and _: 'methods' gives AGENTS-methods.md" },
                    "text": { "type": "string", "maxLength": MAX_TEXT_CHARS, "description": "First text of the file, as Markdown" },
                    "title": { "type": "string", "description": "Title that the user sees in Zinc (default: AI notes)" }
                }
            }),
            output_schema: None,
            annotations: write_hints(false, true),
        },
        ToolDef {
            name: "agent_file_changed".into(),
            title: Some("AI notes changed".into()),
            description: "Call this after you changed an agent file on disk, so that Zinc's search finds the new text.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "minLength": 1, "description": "Key of the agent file" }
                },
                "required": ["key"]
            }),
            output_schema: None,
            annotations: write_hints(false, true),
        },
    ]
}

pub fn call(
    db: &dyn SqlBackend,
    name: &str,
    args: &Map<String, Value>,
    opts: &McpOptions<'_>,
) -> Option<CoreResult<ToolResult>> {
    match name {
        "create_agent_file" | "agent_file_changed" => Some(run(db, name, args, opts)),
        _ => None,
    }
}

const COLUMNS: &str = "i.key, i.title, i.library_id, a.path";

/// Neither the file nor its paper is in the Trash. A paper in the Trash does not mark its files.
const NOT_IN_TRASH: &str =
    "i.deleted = 0 AND NOT EXISTS (SELECT 1 FROM items p WHERE p.key = i.parent_key AND p.deleted = 1)";

/// An attachment that is not in the Trash.
fn attachment(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<SqlRow>> {
    let rows = db.query_rows(
        &format!(
            "SELECT {COLUMNS}, {FILE_NAME_COLUMN} FROM items i JOIN attachments a ON a.item_key = i.key
             WHERE i.key = ? AND {NOT_IN_TRASH}"
        ),
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.into_iter().next())
}

fn agent_file(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<SqlRow>> {
    Ok(attachment(db, key)?.filter(|row| is_agent_file(row_file_name(row))))
}

/// Whether this is an agent file in a group whose files the user may only read.
pub(crate) fn is_read_only(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    Ok(agent_file(db, key)?.is_some_and(|row| check_writable(db, &row).is_err()))
}

fn library_of(row: &SqlRow) -> i64 {
    row.get_i64("library_id").unwrap_or(USER_LIBRARY)
}

/// Fails in a group whose files the user may only read: a change would never reach the group.
fn check_writable(db: &dyn SqlBackend, row: &SqlRow) -> CoreResult<()> {
    assert_files_writable(db, library_of(row))
}

fn describe(db: &dyn SqlBackend, row: &SqlRow, base: Option<&str>, opts: &McpOptions<'_>) -> Value {
    let path = resolve_stored_path_with_base(row.get_str("path"), base);
    let mut file = json!({
        "key": row.get_str("key"),
        "file": row_file_name(row),
        "title": row.get_str("title"),
        "hasFile": check_file_exists(path.as_deref(), opts),
        "path": path,
    });
    if check_writable(db, row).is_err() {
        file["readOnly"] = json!(true);
    }
    file
}

/// The agent files that lie directly in the collections of a library, by the key of the collection.
pub(crate) fn in_collections(
    db: &dyn SqlBackend,
    library: i64,
    opts: &McpOptions<'_>,
) -> CoreResult<HashMap<String, Vec<Value>>> {
    let rows = db.query_rows(
        &format!(
            "SELECT ci.collection_key, {COLUMNS}, {FILE_NAME_COLUMN}
             FROM items i JOIN attachments a ON a.item_key = i.key JOIN collection_items ci ON ci.item_key = i.key
             WHERE i.library_id = ? AND i.item_type = 'attachment' AND i.parent_key IS NULL AND i.deleted = 0
             ORDER BY length(file_name), file_name, i.key"
        ),
        &[SqlValue::Integer(library)],
    )?;
    let base = effective_base_dir(opts);
    let mut files: HashMap<String, Vec<Value>> = HashMap::new();
    for row in rows.iter().filter(|row| is_agent_file(row_file_name(row))) {
        let collection = row.get_str("collection_key").unwrap_or_default().to_owned();
        files.entry(collection).or_default().push(describe(db, row, base.as_deref(), opts));
    }
    Ok(files)
}

fn run(db: &dyn SqlBackend, name: &str, args: &Map<String, Value>, opts: &McpOptions<'_>) -> CoreResult<ToolResult> {
    #[cfg(not(target_arch = "wasm32"))]
    return if name == "create_agent_file" { native::create(db, args, opts) } else { native::changed(db, args) };
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (db, name, args, opts);
        Err(CoreError::Unsupported("agent files need the desktop app".to_owned()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use zn_connector::additems::api::{AddFileEnv, AddFileRequest, add_file_with};
    use zn_db::db::items::patch_item;
    use zn_db::files::storage::NativeFs;
    use zn_ops::import::main_db_file;
    use zn_search::extract::service::{ExtractOptions, ExtractSkip, extract_fulltext};
    use zn_search::search::fts::index_item;

    use super::*;
    use crate::mcp::tools::{opt_nonempty_str, req_nonempty_str};

    fn file_name(name: Option<&str>) -> CoreResult<String> {
        let Some(name) = name else {
            return Ok(agent_file_name(None));
        };
        let allowed = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
        if name.chars().count() > MAX_NAME_CHARS || !name.chars().all(allowed) {
            return Err(CoreError::InvalidInput(format!(
                "name can have up to {MAX_NAME_CHARS} letters, digits, - and _"
            )));
        }
        Ok(agent_file_name(Some(name)))
    }

    pub(super) fn create(
        db: &dyn SqlBackend,
        args: &Map<String, Value>,
        opts: &McpOptions<'_>,
    ) -> CoreResult<ToolResult> {
        let collection = opt_nonempty_str(args, "collectionKey")?;
        let item = opt_nonempty_str(args, "itemKey")?;
        let (condition, place) = match (&collection, &item) {
            (Some(key), None) => (
                "i.parent_key IS NULL AND i.key IN (SELECT item_key FROM collection_items WHERE collection_key = ?)",
                key,
            ),
            (None, Some(key)) => ("i.parent_key = ?", key),
            _ => return Err(CoreError::InvalidInput("pass either collectionKey or itemKey".to_owned())),
        };
        let name = opt_nonempty_str(args, "name")?;
        // Many people do not know what `AGENTS.md` is.
        let title = opt_nonempty_str(args, "title")?
            .unwrap_or_else(|| name.as_ref().map_or("AI notes".to_owned(), |name| format!("AI notes: {name}")));
        let name = file_name(name.as_deref())?;
        let text = opt_nonempty_str(args, "text")?.unwrap_or_default();
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(CoreError::InvalidInput(format!("text can have up to {MAX_TEXT_CHARS} characters")));
        }
        let base = effective_base_dir(opts);

        let find = || {
            db.query_rows(
                &format!(
                    "SELECT {COLUMNS}, {FILE_NAME_COLUMN} FROM items i JOIN attachments a ON a.item_key = i.key
                     WHERE i.item_type = 'attachment' AND {NOT_IN_TRASH} AND {condition}"
                ),
                &[SqlValue::Text(place.clone())],
            )
        };
        let answer = |row: &SqlRow, created: bool| {
            let mut file = describe(db, row, base.as_deref(), opts);
            file["created"] = json!(created);
            file
        };
        if let Some(row) = find()?.iter().find(|row| row_file_name(row).eq_ignore_ascii_case(&name)) {
            let mut file = answer(row, false);
            // `hasFile` can be a few seconds old.
            if !file["path"].as_str().is_some_and(|path| Path::new(path).is_file()) {
                return Err(CoreError::http(
                    404,
                    format!("{name} exists, but its file is not on this computer. The user can download it in Zinc"),
                ));
            }
            if !text.is_empty() {
                file["note"] = json!("This file was already there, so your text was not written. Edit the file instead.");
            }
            return Ok(ToolResult::json_value(&file));
        }

        let db_file = main_db_file(db)
            .ok_or_else(|| CoreError::Unsupported("this library has no folder for files".to_owned()))?;
        let request = AddFileRequest {
            name: Some(name),
            parent_key: item.clone(),
            collection_key: collection.clone(),
            ..Default::default()
        };
        // Always Zinc's own storage: in the user's folder for attachments, a second file gets another name.
        let mut env = AddFileEnv::native(Some(&db_file));
        env.managed_dir = None;
        if let Some(view) = env.storage_view.as_mut() {
            view.dir = None;
        }
        let added = add_file_with(db, &NativeFs, &request, Some(text.as_bytes()), &env)?;
        let key = added.data.get("key").and_then(Value::as_str).unwrap_or_default().to_owned();
        patch_item(db, &key, &Map::from_iter([("title".to_owned(), Value::String(title))]))?;
        index_item(db, &key)?;
        // The search finds a file in a collection only after it read it once.
        extract_fulltext(db, Some(&db_file), &key, ExtractOptions { force: true })?;
        match find()?.iter().find(|row| row.get_str("key") == Some(&key)) {
            Some(row) => Ok(ToolResult::json_value(&answer(row, true))),
            None => Err(CoreError::http(404, format!("item not found: {key}"))),
        }
    }

    pub(super) fn changed(db: &dyn SqlBackend, args: &Map<String, Value>) -> CoreResult<ToolResult> {
        let key = req_nonempty_str(args, "key")?;
        let Some(row) = agent_file(db, key)? else {
            return Err(CoreError::InvalidInput(format!("{key} is not an agent file")));
        };
        check_writable(db, &row)?;
        let read = extract_fulltext(db, main_db_file(db).as_deref(), key, ExtractOptions { force: true })?;
        if read.skipped == Some(ExtractSkip::NoFile) {
            return Err(CoreError::http(404, format!("the file of {key} is not on this computer")));
        }
        Ok(ToolResult::json_value(&json!({
            "key": key,
            "file": row_file_name(&row),
            "title": row.get_str("title"),
            "updated": true,
            // False when the user turned the indexing off, or the file does not have the type of a text.
            "searchable": read.skipped.is_none(),
        })))
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use crate::mcp::tools::call_builtin_tool;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    struct Library {
        db: RusqliteBackend,
        dir: std::path::PathBuf,
    }

    impl Drop for Library {
        fn drop(&mut self) {
            if let Err(e) = std::fs::remove_dir_all(&self.dir) {
                eprintln!("could not remove {}: {e}", self.dir.display());
            }
        }
    }

    impl Library {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zn-agent-files-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let db = RusqliteBackend::open_library(dir.join("library.sqlite").to_str().unwrap()).unwrap();
            db.execute_batch(
                "INSERT INTO collections(key, name, parent_key, library_id) VALUES('COLLAAA2', 'Project', NULL, 1);
                 INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
                 VALUES('PAPERAA2', 'journalArticle', 'A paper', '{\"itemType\":\"journalArticle\",\"title\":\"A paper\"}', '2026-01-01', '2026-01-01', 1);
                 INSERT INTO libraries(id, type, group_id, name, editable) VALUES(2, 'group', 7, 'Read-only', 0);
                 INSERT INTO collections(key, name, parent_key, library_id) VALUES('GROUPAA2', 'Theirs', NULL, 2);",
            )
            .unwrap();
            Self { db, dir }
        }

        fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
            let result = call_builtin_tool(&self.db, tool, &args, &McpOptions::default());
            let text = result.content[0].text.clone();
            if result.is_error == Some(true) {
                return Err(text);
            }
            Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
        }

        fn found(&self, query: &str) -> Value {
            self.call("search_library", json!({ "query": query })).unwrap()["total"].clone()
        }
    }

    #[test]
    fn a_collection_gets_an_agent_file_that_later_assistants_see() {
        let library = Library::new("collection");
        let args = json!({ "collectionKey": "COLLAAA2", "title": "Open questions" });
        let made = library.call("create_agent_file", args.clone()).unwrap();
        assert_eq!((&made["created"], &made["title"], &made["hasFile"]), (&json!(true), &json!("Open questions"), &json!(true)));
        let path = std::path::PathBuf::from(made["path"].as_str().unwrap());
        assert_eq!(path.file_name().unwrap(), "AGENTS.md");
        assert_eq!(std::fs::read(&path).unwrap(), b"");

        std::fs::write(&path, "The zymurgy measurement is open.").unwrap();
        assert_eq!((library.found("questions"), library.found("zymurgy")), (json!(1), json!(0)));
        library.call("agent_file_changed", json!({ "key": made["key"] })).unwrap();
        assert_eq!(library.found("zymurgy"), json!(1));

        let mut args = args;
        args["text"] = json!("Another text.");
        let again = library.call("create_agent_file", args).unwrap();
        assert_eq!((&again["created"], &again["key"]), (&json!(false), &made["key"]));
        assert!(again["note"].as_str().unwrap().contains("not written"));
        assert!(std::fs::read_to_string(&path).unwrap().contains("zymurgy"), "an existing file stays as it is");

        let more = json!({ "collectionKey": "COLLAAA2", "name": "methods", "text": "Cooling with a **quokka**." });
        let more = library.call("create_agent_file", more).unwrap();
        assert_eq!(std::fs::read_to_string(more["path"].as_str().unwrap()).unwrap(), "Cooling with a **quokka**.");
        assert_eq!(library.found("quokka"), json!(1));
        assert_eq!((&more["title"], &more["file"]), (&json!("AI notes: methods"), &json!("AGENTS-methods.md")));
        let listed = library.call("list_collections", json!({})).unwrap();
        let files = listed["collections"][0]["agentFiles"].as_array().unwrap();
        assert_eq!(files.iter().map(|f| &f["path"]).collect::<Vec<_>>(), [&made["path"], &more["path"]]);
    }

    #[test]
    fn the_folder_for_attachments_does_not_get_agent_files() {
        let library = Library::new("folder");
        let folder = library.dir.join("papers");
        let config = json!({ "storage": { "dir": folder, "auto": true, "rename": true } });
        let config_file = zn_db::files::storage::config_file_for(library.dir.join("library.sqlite").to_str().unwrap());
        std::fs::write(config_file, config.to_string()).unwrap();
        for place in [json!({ "collectionKey": "COLLAAA2" }), json!({ "itemKey": "PAPERAA2" })] {
            let made = library.call("create_agent_file", place).unwrap();
            let path = Path::new(made["path"].as_str().unwrap());
            assert_eq!(access(&library.db, path).unwrap(), Some(Access::Full), "{made}");
            assert_eq!((&made["file"], &made["title"]), (&json!("AGENTS.md"), &json!("AI notes")));
        }
        assert!(!folder.exists());
    }

    #[test]
    fn a_file_that_is_missing_or_read_only_is_not_offered_for_changes() {
        let library = Library::new("missing");
        let place = json!({ "collectionKey": "COLLAAA2" });
        let made = library.call("create_agent_file", place.clone()).unwrap();
        assert!(made.get("readOnly").is_none());
        let key = made["key"].as_str().unwrap();
        library.db.execute("UPDATE items SET library_id = 2 WHERE key = ?", &[SqlValue::Text(key.to_owned())]).unwrap();
        assert_eq!(library.call("create_agent_file", place.clone()).unwrap()["readOnly"], true);
        assert!(library.call("agent_file_changed", json!({ "key": key })).unwrap_err().contains("read-only"));
        let path = Path::new(made["path"].as_str().unwrap());
        assert_eq!(access(&library.db, path).unwrap(), Some(Access::ReadOnly));
        library.db.execute("UPDATE libraries SET editable = 1 WHERE id = 2", &[]).unwrap();
        assert_eq!(access(&library.db, path).unwrap(), Some(Access::Shared("AI notes".to_owned())));
        library.db.execute("UPDATE items SET deleted = 1 WHERE key = ?", &[SqlValue::Text(key.to_owned())]).unwrap();
        assert_eq!(access(&library.db, path).unwrap(), None, "in the Trash");
        library.db.execute("UPDATE items SET deleted = 0 WHERE key = ?", &[SqlValue::Text(key.to_owned())]).unwrap();
        std::fs::remove_file(made["path"].as_str().unwrap()).unwrap();
        assert!(library.call("create_agent_file", place).unwrap_err().contains("not on this computer"));
    }

    #[test]
    fn a_paper_gets_its_own_agent_file() {
        let library = Library::new("paper");
        let made = library.call("create_agent_file", json!({ "itemKey": "PAPERAA2" })).unwrap();
        let item = library.call("get_item", json!({ "key": "PAPERAA2" })).unwrap();
        assert_eq!(item["children"][0]["path"], made["path"], "{item}");
        assert_eq!(item["children"][0]["contentType"], "text/markdown");
        let other = Path::new(made["path"].as_str().unwrap()).with_file_name("notes.txt");
        std::fs::write(&other, "").unwrap();
        assert_eq!(access(&library.db, &other).unwrap(), None, "another file in the same folder");
        assert!(item["children"][0].get("readOnly").is_none());

        library.db.execute("UPDATE items SET deleted = 1 WHERE key = 'PAPERAA2'", &[]).unwrap();
        assert_eq!(access(&library.db, Path::new(made["path"].as_str().unwrap())).unwrap(), None, "paper in the Trash");
        library.call("agent_file_changed", json!({ "key": made["key"] })).unwrap_err();
        library.call("create_agent_file", json!({ "itemKey": "PAPERAA2" })).unwrap_err();
        library.db.execute("UPDATE items SET deleted = 0 WHERE key = 'PAPERAA2'", &[]).unwrap();
        let listed = library.call("list_collections", json!({})).unwrap();
        assert!(listed["collections"][0].get("agentFiles").is_none(), "{listed}");
        library.db.execute("UPDATE items SET library_id = 2", &[]).unwrap();
        let item = library.call("get_item", json!({ "key": "PAPERAA2" })).unwrap();
        assert_eq!(item["children"][0]["readOnly"], true);
    }

    #[test]
    fn an_agent_file_is_not_the_text_of_its_paper() {
        let library = Library::new("fulltext");
        let made = library.call("create_agent_file", json!({ "itemKey": "PAPERAA2" })).unwrap();
        std::fs::write(made["path"].as_str().unwrap(), "zymurgy").unwrap();
        let changed = library.call("agent_file_changed", json!({ "key": made["key"] })).unwrap();
        assert_eq!(changed["searchable"], true);
        let text = |key: &Value| library.call("get_fulltext", json!({ "key": key })).unwrap().to_string();
        assert!(text(&json!("PAPERAA2")).contains("No full text"));
        assert!(text(&made["key"]).contains("zymurgy"));
    }

    #[test]
    fn an_agent_file_keeps_its_name_when_the_files_of_its_paper_are_renamed() {
        let library = Library::new("rename");
        let made = library.call("create_agent_file", json!({ "itemKey": "PAPERAA2" })).unwrap();
        let keys = |key: &str| zn_db::files::zotmoov::attachment_keys_of(&library.db, &[key.to_owned()]).unwrap();
        assert!(keys("PAPERAA2").is_empty());
        let key = made["key"].as_str().unwrap();
        assert_eq!(keys(key), [key], "the user can still rename the file itself");
    }

    #[test]
    fn wrong_calls_change_nothing() {
        let library = Library::new("wrong");
        for args in [
            json!({}),
            json!({ "collectionKey": "COLLAAA2", "itemKey": "PAPERAA2" }),
            json!({ "collectionKey": "NOPE0000" }),
            json!({ "collectionKey": "GROUPAA2" }),
            json!({ "collectionKey": "COLLAAA2", "name": "../escape" }),
            json!({ "collectionKey": "COLLAAA2", "name": "a.b" }),
            json!({ "collectionKey": "COLLAAA2", "text": "a".repeat(MAX_TEXT_CHARS + 1) }),
            json!({ "collectionKey": "COLLAAA2", "name": "a".repeat(MAX_NAME_CHARS + 1) }),
        ] {
            assert!(library.call("create_agent_file", args.clone()).is_err(), "{args}");
        }
        assert!(library.call("agent_file_changed", json!({ "key": "PAPERAA2" })).is_err());
        let rows = library.db.query_rows("SELECT 1 FROM attachments", &[]).unwrap();
        assert!(rows.is_empty() && !library.dir.join("storage").exists());
        let longest = json!({ "collectionKey": "COLLAAA2", "name": "a".repeat(MAX_NAME_CHARS), "text": "a".repeat(MAX_TEXT_CHARS) });
        library.call("create_agent_file", longest).unwrap();
    }
}
