//! Shared fixtures for the Better BibTeX parity tests (`core/test/bbt/{keys,http,rpc-methods}.test.ts`).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Value};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_bbt::types::KeyInfo;
use zn_db::db::collections::{create_collection, CreateCollectionOptions};
use zn_db::db::items::{create_item, patch_item, CreateItemOptions};
use zn_db::db::rusqlite_backend::RusqliteBackend;

use super::{get_key_infos, handle_bbt_request, BbtHost, Pick};

/// The default-formula key of the "Smith" fixture article.
pub(super) const KEY_A: &str = "smithDeepLearningRadiology2020";

pub(super) struct MemFs(pub RefCell<HashMap<String, Vec<u8>>>);

impl MemFs {
    pub fn new() -> Self {
        Self(RefCell::new(HashMap::new()))
    }
}

impl FsBackend for MemFs {
    fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
        self.0
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| CoreError::Io("not found".into()))
    }
    fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
        self.0.borrow_mut().insert(path.to_owned(), data.to_vec());
        Ok(())
    }
    fn exists(&self, path: &str) -> bool {
        self.0.borrow().contains_key(path)
    }
    fn remove_file(&self, path: &str) -> CoreResult<()> {
        self.0.borrow_mut().remove(path);
        Ok(())
    }
    fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
        Ok(())
    }
    fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
        Ok(Vec::new())
    }
    fn file_size(&self, path: &str) -> CoreResult<u64> {
        self.0
            .borrow()
            .get(path)
            .map(|b| b.len() as u64)
            .ok_or_else(|| CoreError::Io("not found".into()))
    }
}

/// A host with a scriptable selection and picker.
pub(super) struct Host {
    pub selected: Vec<String>,
    /// `None`: no picker window. `Some(None)`: the picker is dismissed. `Some(Some(picks))`: the user picked.
    pub picker: Option<Option<Vec<Pick>>>,
}

impl Host {
    pub fn plain() -> Self {
        Self {
            selected: Vec::new(),
            picker: None,
        }
    }
}

impl BbtHost for Host {
    fn selected_item_keys(&mut self) -> Vec<String> {
        self.selected.clone()
    }
    fn has_picker(&self) -> bool {
        self.picker.is_some()
    }
    fn pick_interactively(
        &mut self,
        _format: &str,
        _params: &BTreeMap<String, String>,
    ) -> Option<Vec<Pick>> {
        self.picker.clone().flatten()
    }
}

pub(super) fn mem() -> RusqliteBackend {
    RusqliteBackend::open_library(":memory:").expect("in-memory library")
}

/// The article most key tests use: `smithDeepLearningRadiology2020` under the default formula.
pub(super) fn smith() -> Value {
    json!({
        "itemType": "journalArticle",
        "title": "Deep learning for radiology",
        "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
        "date": "2020-05-01"
    })
}

/// `smith()` with some fields replaced.
pub(super) fn smith_with(extra: Value) -> Value {
    let mut v = smith();
    for (k, val) in extra.as_object().expect("extra is an object") {
        v[k.as_str()] = val.clone();
    }
    v
}

/// Create an item with a fixed key and `dateAdded` (the order duplicate keys follow).
pub(super) fn add_item(db: &dyn SqlBackend, key: &str, data: Value, added: &str) {
    create_item(
        db,
        data.as_object().expect("item data is an object"),
        None,
        CreateItemOptions {
            key: Some(key.to_owned()),
            now_iso: Some(added.to_owned()),
        },
    )
    .expect("create item");
}

/// Edit an item through the normal update path.
pub(super) fn patch(db: &dyn SqlBackend, key: &str, changes: Value) {
    patch_item(db, key, changes.as_object().expect("changes are an object")).expect("patch item");
}

/// Store one Better BibTeX setting the way the settings route does (JSON value).
pub(super) fn set_setting(db: &dyn SqlBackend, name: &str, value: Value) {
    db.execute(
        "INSERT INTO bbt_settings(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[
            SqlValue::Text(name.to_owned()),
            SqlValue::Text(value.to_string()),
        ],
    )
    .expect("store setting");
}

pub(super) fn info_of(db: &dyn SqlBackend, item: &str) -> Option<KeyInfo> {
    get_key_infos(db, &[item.to_owned()])
        .expect("key infos")
        .remove(item)
        .flatten()
}

pub(super) fn key_of(db: &dyn SqlBackend, item: &str) -> Option<String> {
    info_of(db, item).map(|i| i.key)
}

pub(super) fn count(db: &dyn SqlBackend, sql: &str, params: &[SqlValue]) -> i64 {
    db.query_rows(sql, params).expect("count query")[0]
        .get_i64("n")
        .expect("count column n")
}

/// One HTTP call into `handle_bbt_request`.
pub(super) fn call(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    host: &mut dyn BbtHost,
    method: &str,
    path_and_query: &str,
    body: Option<&[u8]>,
) -> ApiResponse {
    let (path, raw_q) = path_and_query
        .split_once('?')
        .map(|(p, q)| (p, Some(q)))
        .unwrap_or((path_and_query, None));
    let mut headers = BTreeMap::new();
    if body.is_some() {
        headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    }
    let req = ApiRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query: BTreeMap::new(),
        headers,
        body: body.map(|b| b.to_vec()),
    };
    handle_bbt_request(db, fs, host, &req, raw_q).expect("a /better-bibtex route")
}

pub(super) fn get(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    host: &mut dyn BbtHost,
    path_and_query: &str,
) -> ApiResponse {
    call(db, fs, host, "GET", path_and_query, None)
}

pub(super) fn text(res: &ApiResponse) -> String {
    String::from_utf8(res.body.clone()).expect("UTF-8 body")
}

pub(super) fn body_json(res: &ApiResponse) -> Value {
    serde_json::from_slice(&res.body).expect("JSON body")
}

/// One JSON-RPC call over POST, answered as JSON.
pub(super) fn rpc(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    host: &mut dyn BbtHost,
    method: &str,
    params: Value,
) -> Value {
    let body = serde_json::to_vec(
        &json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": 7 }),
    )
    .expect("encode request");
    body_json(&call(
        db,
        fs,
        host,
        "POST",
        "/better-bibtex/json-rpc",
        Some(&body),
    ))
}

/// The library the `http.test.ts` fixture builds: a Smith article (tag `ml`, in collection `Thesis`) with a note and a
/// PDF, and a Brown book with a pinned key. Returns the database and the `Thesis` collection key.
pub(super) fn http_fixture() -> (RusqliteBackend, String) {
    let db = mem();
    let thesis = create_collection(
        &db,
        "Thesis",
        None,
        None,
        CreateCollectionOptions::default(),
    )
    .expect("create collection")
    .key;
    add_item(
        &db,
        "AAAAAAA1",
        json!({
            "itemType": "journalArticle",
            "title": "Deep learning for radiology",
            "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
            "date": "2020-05-01",
            "tags": [{ "tag": "ml" }],
            "collections": [thesis.clone()]
        }),
        "2024-01-01T00:00:00Z",
    );
    add_item(
        &db,
        "BBBBBBB2",
        json!({
            "itemType": "book",
            "title": "Surgical anatomy",
            "creators": [{ "creatorType": "author", "firstName": "Cara", "lastName": "Brown" }],
            "date": "2018",
            "citationKey": "brown-anatomy"
        }),
        "2024-01-02T00:00:00Z",
    );
    add_item(
        &db,
        "NOTE0001",
        json!({ "itemType": "note", "note": "<p>my note</p>", "parentItem": "AAAAAAA1" }),
        "2024-01-03T00:00:00Z",
    );
    add_item(
        &db,
        "ATT00001",
        json!({
            "itemType": "attachment",
            "title": "pdf",
            "contentType": "application/pdf",
            "linkMode": "imported_file",
            "parentItem": "AAAAAAA1"
        }),
        "2024-01-04T00:00:00Z",
    );
    db.execute(
        "UPDATE attachments SET path = 'C:/x/p.pdf' WHERE item_key = 'ATT00001'",
        &[],
    )
    .expect("set attachment path");
    (db, thesis)
}
