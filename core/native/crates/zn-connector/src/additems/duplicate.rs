//! Top-level item duplication (`core/src/additems/duplicate.ts`).
//!
//! Copies item type, fields, creators, tags, collections, and relations without children.
//! Standalone attachments keep their file (copied for imported_file), link, or URL.

use serde_json::{json, Map, Value};

use crate::additems::api::{add_file_with, add_link, AddFileEnv, AddFileRequest, AddLinkRequest};
use zn_db::db::items::{
    create_item, get_item_detail, patch_item, CreateItemOptions, ItemDetail,
};
use zn_db::db::libraries::{library_of_item, USER_LIBRARY};
use zn_base::error::{CoreError, CoreResult};
use zn_db::files::storage::resolve_stored_path_with_base;
use zn_ops::maintenance::erase_items_with_fs;
use zn_search::search::fts::index_item;
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};

fn path_basename(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or(s)
}

/// Duplicate a top-level item (regular item, standalone note, or standalone attachment) over `SqlBackend` + `FsBackend`.
pub fn duplicate_item_with_fs(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    key: &str,
    env: &AddFileEnv,
) -> CoreResult<ItemDetail> {
    let rows = db.query_rows(
        "SELECT i.item_type, i.parent_key, i.data, a.link_mode, a.content_type, a.path, a.url
         FROM items i LEFT JOIN attachments a ON a.item_key = i.key WHERE i.key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        return Err(CoreError::http(404, "item not found"));
    };
    if row.get_str("parent_key").is_some_and(|s| !s.is_empty()) {
        return Err(CoreError::http(400, "only top-level items can be duplicated"));
    }
    let item_type = row.get_str("item_type").unwrap_or("");
    if item_type == "annotation" {
        return Err(CoreError::http(400, "annotations cannot be duplicated"));
    }

    let raw_data = row.get_str("data").unwrap_or("{}");
    let data: Map<String, Value> = serde_json::from_str(raw_data)?;

    let collections: Vec<String> = db
        .query_rows(
            "SELECT collection_key FROM collection_items WHERE item_key = ? ORDER BY collection_key",
            &[SqlValue::Text(key.to_owned())],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("collection_key").map(str::to_owned))
        .collect();

    let tags: Vec<Value> = db
        .query_rows(
            "SELECT tag, type FROM item_tags WHERE item_key = ? ORDER BY tag COLLATE NOCASE",
            &[SqlValue::Text(key.to_owned())],
        )?
        .into_iter()
        .filter_map(|r| {
            let tag = r.get_str("tag")?.to_owned();
            let ty = r.get_i64("type").unwrap_or(0);
            Some(if ty != 0 {
                json!({ "tag": tag, "type": ty })
            } else {
                json!({ "tag": tag })
            })
        })
        .collect();

    let relations: Map<String, Value> = data
        .get("relations")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if item_type == "attachment" {
        let title = data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let library_id = library_of_item(db, key)?.unwrap_or(USER_LIBRARY);
        let link_mode = row.get_str("link_mode").unwrap_or("");
        let mut copy = if link_mode == "linked_url" {
            let url = row
                .get_str("url")
                .or_else(|| data.get("url").and_then(Value::as_str))
                .unwrap_or("")
                .to_owned();
            add_link(
                db,
                &AddLinkRequest {
                    url: Some(url),
                    title: (!title.is_empty()).then_some(title.clone()),
                    library_id: Some(library_id),
                    ..Default::default()
                },
                env.now_iso.as_deref(),
            )?
        } else {
            let raw_path = row
                .get_str("path")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CoreError::http(400, "the attachment has no file"))?;
            let abs = resolve_stored_path_with_base(Some(raw_path), env.base_dir.as_deref())
                .ok_or_else(|| {
                    CoreError::http(
                        400,
                        "the attachment's file location cannot be resolved (is the base directory set?)",
                    )
                })?;
            let mode = if link_mode == "linked_file" {
                "linked_file"
            } else {
                "imported_file"
            };
            add_file_with(
                db,
                fs,
                &AddFileRequest {
                    mode: Some(mode.to_owned()),
                    path: Some(abs.clone()),
                    content_type: row.get_str("content_type").map(str::to_owned),
                    name: Some(path_basename(&abs).to_owned()),
                    library_id: Some(library_id),
                    ..Default::default()
                },
                None,
                env,
            )?
        };

        let mut patch = Map::new();
        if !collections.is_empty() {
            patch.insert(
                "collections".into(),
                Value::Array(collections.into_iter().map(Value::String).collect()),
            );
        }
        if !tags.is_empty() {
            patch.insert("tags".into(), Value::Array(tags));
        }
        if !relations.is_empty() {
            patch.insert("relations".into(), Value::Object(relations));
        }
        let copy_title = copy
            .data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !title.is_empty() && title != copy_title {
            patch.insert("title".into(), Value::String(title));
        }
        if !patch.is_empty() {
            let copy_key = copy
                .data
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            match patch_item(db, &copy_key, &patch) {
                Ok(patched) => copy = patched,
                Err(e) => {
                    let _ = erase_items_with_fs(
                        db,
                        Some(fs),
                        &[copy_key],
                        env.own_storage_dir.as_deref(),
                        None,
                    );
                    return Err(e);
                }
            }
        }
        return Ok(copy);
    }

    let mut fields = Map::new();
    for (k, v) in data {
        if matches!(
            k.as_str(),
            "key"
                | "version"
                | "dateAdded"
                | "dateModified"
                | "deleted"
                | "parentItem"
                | "tags"
                | "collections"
                | "relations"
                | "itemType"
        ) {
            continue;
        }
        fields.insert(k, v);
    }
    fields.insert("itemType".into(), Value::String(item_type.to_owned()));
    fields.insert("tags".into(), Value::Array(tags));
    fields.insert(
        "collections".into(),
        Value::Array(collections.into_iter().map(Value::String).collect()),
    );
    fields.insert("relations".into(), Value::Object(relations));

    let lib = library_of_item(db, key)?;
    let detail = create_item(db, &fields, lib, CreateItemOptions::default())?;
    let copy_key = detail
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let _ = index_item(db, &copy_key);
    get_item_detail(db, &copy_key)?.ok_or_else(|| CoreError::Sql("duplicated item missing".into()))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn duplicate_item(
    db: &dyn SqlBackend,
    db_file: Option<&str>,
    key: &str,
) -> CoreResult<ItemDetail> {
    let fs = zn_db::files::storage::NativeFs;
    let env = AddFileEnv::native(db_file);
    duplicate_item_with_fs(db, &fs, key, &env)
}

/// Duplicate with no file access, as in the browser edition: regular items, notes and linked web pages copy as
/// usual; an attachment that has a file is refused with a plain message.
#[cfg(any(test, target_arch = "wasm32"))]
fn duplicate_item_without_files(db: &dyn SqlBackend, key: &str) -> CoreResult<ItemDetail> {
    struct NoFs;

    fn no_files() -> CoreError {
        CoreError::http(400, "Files cannot be copied in the browser version")
    }

    impl FsBackend for NoFs {
        fn read_bytes(&self, _path: &str) -> CoreResult<Vec<u8>> {
            Err(no_files())
        }
        fn write_bytes(&self, _path: &str, _data: &[u8]) -> CoreResult<()> {
            Err(no_files())
        }
        fn exists(&self, _path: &str) -> bool {
            false
        }
        fn remove_file(&self, _path: &str) -> CoreResult<()> {
            Err(no_files())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Err(no_files())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Err(no_files())
        }
        fn file_size(&self, _path: &str) -> CoreResult<u64> {
            Err(no_files())
        }
    }

    let has_file = db
        .query_rows(
            "SELECT link_mode FROM attachments WHERE item_key = ?",
            &[SqlValue::Text(key.to_owned())],
        )?
        .first()
        .and_then(|row| row.get_str("link_mode").map(str::to_owned))
        .is_some_and(|mode| mode != "linked_url");
    if has_file {
        return Err(no_files());
    }
    duplicate_item_with_fs(db, &NoFs, key, &AddFileEnv::default())
}

#[cfg(target_arch = "wasm32")]
pub fn duplicate_item(
    db: &dyn SqlBackend,
    _db_file: Option<&str>,
    key: &str,
) -> CoreResult<ItemDetail> {
    duplicate_item_without_files(db, key)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::collections::{create_collection, CreateCollectionOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct MemFs {
        files: RefCell<HashMap<String, Vec<u8>>>,
    }
    impl MemFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(HashMap::new()),
            }
        }
        fn norm(p: &str) -> String {
            p.replace('\\', "/")
        }
    }
    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.files
                .borrow()
                .get(&Self::norm(path))
                .cloned()
                .ok_or_else(|| CoreError::Io(format!("not found: {path}")))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.files.borrow_mut().insert(Self::norm(path), data.to_vec());
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.files.borrow().contains_key(&Self::norm(path))
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.files.borrow_mut().remove(&Self::norm(path));
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            self.files
                .borrow()
                .get(&Self::norm(path))
                .map(|b| b.len() as u64)
                .ok_or_else(|| CoreError::Io(format!("not found: {path}")))
        }
    }

    #[test]
    fn duplicate_article_attachment_note_and_errors() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let fs = MemFs::new();
        let env = AddFileEnv {
            own_storage_dir: Some("/mem/storage".into()),
            ..Default::default()
        };
        create_collection(
            &db,
            "Coll",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA1".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let other = create_item(
            &db,
            json!({ "itemType": "book", "title": "Related book" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions::default(),
        )
        .unwrap();
        let other_key = other.data["key"].as_str().unwrap().to_owned();
        let src = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "A paper",
                "publicationTitle": "BMJ",
                "date": "2023-11-02",
                "creators": [
                    { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Raj", "lastName": "Patel" }
                ],
                "tags": [{ "tag": "liver" }, { "tag": "transplant", "type": 1 }],
                "collections": ["COLLAAA1"],
                "relations": { "dc:relation": format!("http://zotero.org/users/local/ABCD2345/items/{other_key}") }
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions::default(),
        )
        .unwrap();
        let src_key = src.data["key"].as_str().unwrap().to_owned();
        let child_note = create_item(
            &db,
            json!({ "itemType": "note", "note": "<p>child note</p>", "parentItem": src_key })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions::default(),
        )
        .unwrap();

        let copy = duplicate_item_with_fs(&db, &fs, &src_key, &env).unwrap();
        assert_ne!(copy.data["key"], src.data["key"]);
        assert_eq!(copy.data["title"], "A paper");
        assert_eq!(copy.data["publicationTitle"], "BMJ");
        assert_eq!(copy.collections, vec!["COLLAAA1"]);
        assert_eq!(copy.tags.len(), 2);
        assert!(copy.children.is_empty());
        assert_eq!(copy.data["relations"], src.data["relations"]);

        // Standalone attachment copies its file
        let att = add_file_with(
            &db,
            &fs,
            &AddFileRequest {
                name: Some("scan.pdf".into()),
                content_type: Some("application/pdf".into()),
                data_base64: Some("JVBERi0xLjQK".into()),
                ..Default::default()
            },
            None,
            &env,
        )
        .unwrap();
        let att_key = att.data["key"].as_str().unwrap().to_owned();
        let att_copy = duplicate_item_with_fs(&db, &fs, &att_key, &env).unwrap();
        let copy_att_key = att_copy.data["key"].as_str().unwrap().to_owned();
        assert_ne!(copy_att_key, att_key);
        assert!(fs.exists(&format!("/mem/storage/{copy_att_key}/scan.pdf")));

        // Child items and unknown keys are refused
        let child_key = child_note.data["key"].as_str().unwrap();
        assert!(matches!(
            duplicate_item_with_fs(&db, &fs, child_key, &env),
            Err(CoreError::Http { status: 400, .. })
        ));
        assert!(matches!(
            duplicate_item_with_fs(&db, &fs, "ZZZZZZZZ", &env),
            Err(CoreError::Http { status: 404, .. })
        ));
    }

    #[test]
    fn duplicate_without_file_access_copies_items_and_links_but_refuses_files() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let make = |value: Value| {
            create_item(
                &db,
                value.as_object().unwrap(),
                None,
                CreateItemOptions::default(),
            )
            .unwrap()
            .data["key"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let article = make(json!({
            "itemType": "journalArticle",
            "title": "A paper",
            "tags": [{ "tag": "liver" }]
        }));
        let note = make(json!({ "itemType": "note", "note": "<p>thought</p>" }));
        let link = add_link(
            &db,
            &AddLinkRequest {
                url: Some("https://example.org/page".into()),
                title: Some("Saved page".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let link_key = link.data["key"].as_str().unwrap().to_owned();

        let copy = duplicate_item_without_files(&db, &article).unwrap();
        assert_ne!(copy.data["key"], json!(article));
        assert_eq!(copy.data["title"], "A paper");
        assert_eq!(copy.tags.len(), 1);
        let note_copy = duplicate_item_without_files(&db, &note).unwrap();
        assert_eq!(note_copy.data["note"], "<p>thought</p>");
        let link_copy = duplicate_item_without_files(&db, &link_key).unwrap();
        assert_eq!(link_copy.data["url"], "https://example.org/page");
        assert_ne!(link_copy.data["key"], link.data["key"]);

        // An attachment with a stored file cannot be copied without file access: nothing is created.
        let file = make(json!({
            "itemType": "attachment", "linkMode": "imported_file", "title": "paper.pdf",
            "contentType": "application/pdf", "filename": "paper.pdf"
        }));
        db.execute(
            "INSERT OR REPLACE INTO attachments(item_key, link_mode, content_type, path, url)
             VALUES(?, 'imported_file', 'application/pdf', 'paper.pdf', NULL)",
            &[SqlValue::Text(file.clone())],
        )
        .unwrap();
        let before = db
            .query_rows("SELECT COUNT(*) AS n FROM items", &[])
            .unwrap()[0]
            .get_i64("n");
        let err = duplicate_item_without_files(&db, &file).unwrap_err();
        assert!(err.to_string().contains("Files cannot be copied"), "{err}");
        let after = db
            .query_rows("SELECT COUNT(*) AS n FROM items", &[])
            .unwrap()[0]
            .get_i64("n");
        assert_eq!(before, after);
    }
}
