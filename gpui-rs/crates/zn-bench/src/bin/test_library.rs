//! `zinc-test-library` - writes a small Zinc library file for tests that read a library from disk
//! (the Word add-in's C# library code, the real-Word and LibreOffice suites in `word/sidebar`).
//!
//!   zinc-test-library <new-library.sqlite> < spec.json
//!
//! The library is created with the app's own migrations and item code, so it has exactly the layout
//! the app writes (no copy of the schema lives in the tests). The spec is JSON on standard input:
//!
//!   {
//!     "libraryKey": "ABCDEF12",      optional: the value of meta `library_key`
//!     "withoutFts": false,           optional: drop the full-text `search` table (the add-in's LIKE fallback)
//!     "items": [ { "key": "ITEM0001", "itemType": "journalArticle", "title": "...", ... }, ... ]
//!   }
//!
//! Each entry of `items` is a Zotero item `data` object. `key` (8 letters or digits) is required.
//! `parentItem` makes a child note or attachment (list the parent first). `dateAdded` sets the
//! added date. `deleted: true` puts the item in the trash. Prints `created <path> (<n> items)`.
//!
//! It refuses to touch a file that exists and any file named `library.sqlite`, so it never
//! overwrites someone's library.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{Map, Value};
use std::io::Read;
use std::path::Path;
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_search::search::fts::rebuild_search_index;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let path = match args.next().as_deref() {
        None | Some("-h") | Some("--help") => {
            println!("zinc-test-library <new-library.sqlite> < spec.json   (see the header of this file for the spec)");
            return Ok(());
        }
        Some(p) => p.to_owned(),
    };
    if args.next().is_some() {
        bail!("unexpected extra argument");
    }
    let p = Path::new(&path);
    if p.exists() {
        bail!("{path} already exists: pick a new file name");
    }
    if p.file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("library.sqlite"))
    {
        bail!("refusing to write a file named library.sqlite");
    }

    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("reading the spec from standard input")?;
    let spec: Value = serde_json::from_str(&input).context("the spec is not valid JSON")?;
    let items = spec
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("spec.items must be an array"))?;

    let db = RusqliteBackend::open_library(&path)
        .map_err(|e| anyhow!("cannot create the library: {e}"))?;
    if let Some(k) = spec.get("libraryKey").and_then(Value::as_str) {
        db.execute(
            "INSERT OR REPLACE INTO meta(name, value) VALUES('library_key', ?)",
            &[SqlValue::Text(k.to_owned())],
        )
        .map_err(|e| anyhow!("cannot set the library key: {e}"))?;
    }

    for (i, item) in items.iter().enumerate() {
        let obj: &Map<String, Value> = item
            .as_object()
            .ok_or_else(|| anyhow!("items[{i}] must be an object"))?;
        let key = obj
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("items[{i}].key is required"))?
            .to_owned();
        let opts = CreateItemOptions {
            key: Some(key.clone()),
            now_iso: obj
                .get("dateAdded")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        create_item(&db, obj, None, opts).map_err(|e| anyhow!("items[{i}] ({key}): {e}"))?;
        let trashed = match obj.get("deleted") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
            _ => false,
        };
        if trashed {
            db.execute(
                "UPDATE items SET deleted = 1 WHERE key = ?",
                &[SqlValue::Text(key.clone())],
            )
            .map_err(|e| anyhow!("items[{i}] ({key}): cannot move to the trash: {e}"))?;
        }
    }

    rebuild_search_index(&db).map_err(|e| anyhow!("cannot build the search index: {e}"))?;
    if spec
        .get("withoutFts")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        db.execute_batch("DROP TABLE search")
            .map_err(|e| anyhow!("cannot drop the search table: {e}"))?;
    }
    drop(db);
    println!("created {path} ({} items)", items.len());
    Ok(())
}
