//! Zotero Web API v3 sync over real HTTP, against a local `tiny_http` fake of zotero.org.
//!
//! The fake (`FakeZotero`) speaks the parts of the v3 protocol the sync engine uses: `/keys/current`,
//! `/users/<id>/groups`, `items` and `collections` (version listings, fetch by key, batched POST
//! writes, DELETE), `/deleted`, the file endpoint (302 download, 3-step upload authorisation) and
//! the external blob/upload hosts. It enforces what the real server enforces: the API key, the
//! `If-Unmodified-Since-Version` guard (412), per-object versions, group permissions, and "no API
//! key on external hosts". Every request is logged so the tests can assert on the wire traffic.
//!
//! Two entry points are driven, both with real `ureq` sockets (no mocks, no `HttpBackend` fakes):
//! - `ServicesManager::sync_zotero_with_http` (what the app's "Sync Now" runs for My Library):
//!   download, incremental pull, remote deletes, push (create/edit/delete), conflicts, the 412
//!   re-pull + retry, file download (redirect + checksum) and file upload (new + replaced),
//!   read-only keys and rejected keys.
//! - `zn_sync::websync::service::WebSyncService`: group libraries, `Retry-After` / `Backoff`
//!   pacing, per-object `failed: 412` batch-write conflicts, annotation sync, and snapshot ZIP
//!   downloads/restores. `ServicesManager` only syncs My Library, so these are driven through the
//!   engine below it over real `ureq` sockets: discovery, per-group pull, permissions (editable /
//!   files editable), group push with the group's own library version, group file download +
//!   upload, read-only groups never receiving a write, rate-limit backoff/retry, partial batch
//!   conflicts, annotation pull/push/delete, and snapshot ZIP extraction with traversal filtering.
//!
//! The fake is also a WebDAV server (`/dav/`) for the tests that keep the files there.
//!
//! Not covered (out of scope for this file): file conflict copies.
//!
//! All libraries are throwaway temp libraries (`TempLibraryFixture::empty`); nothing leaves the
//! machine: every API call is routed to the fake by path, whatever base URL the engine built.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Map, Value};
use tiny_http::{Header, Request, Response, Server, StatusCode};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::db::annotations::{delete_annotations, get_annotations, upsert_annotations_at};
use zn_db::db::items::{
    create_item, get_item_detail, patch_item, patch_item_at, CreateItemOptions,
};
use zn_db::db::libraries::library_by_group_id;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::NativeFs;
use zn_services::{resolve_conflict, ConflictResolution, FullSyncSummary, ServicesManager, ZoteroSyncConfig};
use zn_http_fetch::UreqHttpBackend;
use zn_sync::import::resolve_files::md5_bytes;
use zn_sync::websync::keystore::MemoryKeyStore;
use zn_sync::websync::service::{WebSyncOptions, WebSyncService};
use zn_sync::websync::state::FilesMode;
use zn_sync::websync::zip::{write_zip, ZipWriteEntry};
use zn_test_fixtures::TempLibraryFixture;

const API_KEY: &str = "fake-zotero-api-key";
const USER_ID: i64 = 42;
const LAB: i64 = 100;
const READ_ONLY: i64 = 200;

// =================================================================================================
// The fake zotero.org
// =================================================================================================

type Table = BTreeMap<String, (i64, Map<String, Value>)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Item,
    Collection,
}

/// One library on the server: My Library or a group library. `version` is its library version.
#[derive(Default)]
struct Lib {
    version: i64,
    items: Table,
    collections: Table,
    deleted_items: Vec<(String, i64)>,
    deleted_collections: Vec<(String, i64)>,
    files: HashMap<String, Vec<u8>>,
}

impl Lib {
    fn table(&self, kind: Kind) -> &Table {
        match kind {
            Kind::Item => &self.items,
            Kind::Collection => &self.collections,
        }
    }

    fn table_mut(&mut self, kind: Kind) -> &mut Table {
        match kind {
            Kind::Item => &mut self.items,
            Kind::Collection => &mut self.collections,
        }
    }

    /// Stores (or replaces) an item and bumps the library version. Returns the new version.
    fn put_item(&mut self, key: &str, fields: Value) -> i64 {
        self.version += 1;
        let version = self.version;
        let mut data = fields.as_object().cloned().unwrap_or_default();
        data.insert("key".to_owned(), json!(key));
        data.insert("version".to_owned(), json!(version));
        data.entry("itemType")
            .or_insert_with(|| json!("journalArticle"));
        data.entry("title").or_insert_with(|| json!(key));
        data.entry("dateAdded")
            .or_insert_with(|| json!("2026-01-01T00:00:00Z"));
        data.entry("dateModified")
            .or_insert_with(|| json!("2026-01-01T00:00:00Z"));
        data.entry("tags").or_insert_with(|| json!([]));
        data.entry("collections").or_insert_with(|| json!([]));
        data.entry("relations").or_insert_with(|| json!({}));
        self.items.insert(key.to_owned(), (version, data));
        version
    }

    fn put_collection(&mut self, key: &str, name: &str) -> i64 {
        self.version += 1;
        let version = self.version;
        let mut data = Map::new();
        data.insert("key".to_owned(), json!(key));
        data.insert("version".to_owned(), json!(version));
        data.insert("name".to_owned(), json!(name));
        data.insert("parentCollection".to_owned(), json!(false));
        data.insert("relations".to_owned(), json!({}));
        self.collections.insert(key.to_owned(), (version, data));
        version
    }

    fn put_file(&mut self, key: &str, bytes: &[u8]) {
        self.files.insert(key.to_owned(), bytes.to_vec());
    }

    fn remove_item(&mut self, key: &str) {
        self.version += 1;
        self.items.remove(key);
        self.deleted_items.push((key.to_owned(), self.version));
    }

    fn title(&self, key: &str) -> Option<String> {
        self.items
            .get(key)
            .and_then(|(_, data)| data.get("title"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }
}

struct Group {
    record_version: i64,
    name: String,
    owner: i64,
    admins: Vec<i64>,
    members: Vec<i64>,
    library_editing: String,
    file_editing: String,
    lib: Lib,
}

impl Group {
    fn is_admin(&self, user: i64) -> bool {
        self.owner == user || self.admins.contains(&user)
    }

    fn is_member(&self, user: i64) -> bool {
        self.is_admin(user) || self.members.contains(&user)
    }

    /// The server's own rule: admins always, members only when the group lets members edit.
    fn writable_by(&self, user: i64) -> bool {
        self.is_admin(user) || (self.library_editing == "members" && self.is_member(user))
    }

    fn files_writable_by(&self, user: i64) -> bool {
        self.writable_by(user)
            && match self.file_editing.as_str() {
                "members" => self.is_member(user),
                "admins" => self.is_admin(user),
                _ => false,
            }
    }
}

struct PendingUpload {
    md5: String,
    mtime: i64,
}

/// One upload authorisation (step 1 of the file upload), for header assertions.
#[derive(Clone, Debug)]
struct UploadAuth {
    group: Option<i64>,
    key: String,
    md5: String,
    filename: String,
    filesize: u64,
    if_match: Option<String>,
    if_none_match: Option<String>,
}

#[derive(Clone)]
struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

#[derive(Clone)]
struct Logged {
    req: Req,
    status: u16,
}

struct State {
    user_id: i64,
    can_write: bool,
    files_access: bool,
    user: Lib,
    groups: BTreeMap<i64, Group>,
    pending_uploads: HashMap<String, PendingUpload>,
    uploaded: HashMap<String, Vec<u8>>,
    upload_auths: Vec<UploadAuth>,
    next_upload: u64,
    /// Paths on external hosts (blob / upload) that received the Zotero API key.
    key_leaks: Vec<String>,
    /// Run (once each, in order) just before the next library write is evaluated.
    before_write: Vec<Box<dyn FnOnce(&mut State) + Send>>,
    /// One-shot canned replies `(path_substring, reply)` injected on matching API requests.
    inject_api_replies: Vec<(String, Reply)>,
    /// One-shot response headers `(path_substring, name, value)` added to matching 200 API replies.
    extra_api_headers: Vec<(String, String, String)>,
    /// The WebDAV server: path to content. The folder `/dav/zotero/` always exists.
    dav: BTreeMap<String, Vec<u8>>,
    log: Vec<Logged>,
}

impl State {
    fn new() -> Self {
        Self {
            user_id: USER_ID,
            can_write: true,
            files_access: true,
            user: Lib::default(),
            groups: BTreeMap::new(),
            pending_uploads: HashMap::new(),
            uploaded: HashMap::new(),
            upload_auths: Vec::new(),
            next_upload: 1,
            key_leaks: Vec::new(),
            before_write: Vec::new(),
            inject_api_replies: Vec::new(),
            extra_api_headers: Vec::new(),
            dav: BTreeMap::new(),
            log: Vec::new(),
        }
    }

    fn add_group(
        &mut self,
        id: i64,
        name: &str,
        owner: i64,
        library_editing: &str,
        file_editing: &str,
    ) {
        self.groups.insert(
            id,
            Group {
                record_version: 1,
                name: name.to_owned(),
                owner,
                admins: Vec::new(),
                members: vec![self.user_id],
                library_editing: library_editing.to_owned(),
                file_editing: file_editing.to_owned(),
                lib: Lib::default(),
            },
        );
    }
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn json(status: u16, value: &Value, version: Option<i64>) -> Self {
        let mut reply = Self {
            status,
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body: serde_json::to_vec(value).unwrap_or_default(),
        };
        if let Some(v) = version {
            reply = reply.with_version(v);
        }
        reply
    }

    fn text(status: u16, message: &str) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".to_owned(), "text/plain".to_owned())],
            body: message.as_bytes().to_vec(),
        }
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn with_version(self, version: i64) -> Self {
        self.with_header("Last-Modified-Version", &version.to_string())
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        if byte == b'%' && i + 2 < bytes.len() {
            let decoded = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            if let Some(value) = decoded {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(byte);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_form(raw: &str) -> HashMap<String, String> {
    raw.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn read_request(request: &mut Request) -> Req {
    let method = request.method().to_string();
    let raw_url = request.url().to_owned();
    let (path, query_text) = match raw_url.split_once('?') {
        Some((path, query)) => (path.to_owned(), query.to_owned()),
        None => (raw_url.clone(), String::new()),
    };
    let mut headers = HashMap::new();
    for header in request.headers() {
        let line = header.to_string();
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let mut body = Vec::new();
    let _ = request.as_reader().read_to_end(&mut body);
    Req {
        method,
        path,
        query: parse_form(&query_text),
        headers,
        body,
    }
}

fn respond(request: Request, reply: Reply) {
    let headers: Vec<Header> = reply
        .headers
        .iter()
        .filter_map(|(name, value)| Header::from_bytes(name.as_bytes(), value.as_bytes()).ok())
        .collect();
    if reply.body.is_empty() {
        let mut response = Response::empty(StatusCode(reply.status));
        for header in headers {
            response.add_header(header);
        }
        let _ = request.respond(response);
    } else {
        let mut response =
            Response::from_data(reply.body).with_status_code(StatusCode(reply.status));
        for header in headers {
            response.add_header(header);
        }
        let _ = request.respond(response);
    }
}

fn serve(server: Server, state: Arc<Mutex<State>>, stop: Arc<AtomicBool>, base: String) {
    while !stop.load(Ordering::Relaxed) {
        let mut request = match server.recv_timeout(Duration::from_millis(25)) {
            Ok(Some(request)) => request,
            Ok(None) => continue,
            Err(_) => break,
        };
        let parsed = read_request(&mut request);
        let reply = {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            let reply = route(&mut st, &base, &parsed);
            st.log.push(Logged {
                req: parsed,
                status: reply.status,
            });
            reply
        };
        respond(request, reply);
    }
}

fn lib_of(st: &State, group: Option<i64>) -> &Lib {
    match group {
        None => &st.user,
        Some(id) => &st.groups[&id].lib,
    }
}

fn lib_mut(st: &mut State, group: Option<i64>) -> &mut Lib {
    match group {
        None => &mut st.user,
        Some(id) => &mut st.groups.get_mut(&id).expect("group exists").lib,
    }
}

fn may_write(st: &State, group: Option<i64>) -> bool {
    st.can_write
        && match group {
            None => true,
            Some(id) => st.groups[&id].writable_by(st.user_id),
        }
}

fn may_write_files(st: &State, group: Option<i64>) -> bool {
    st.can_write
        && st.files_access
        && match group {
            None => true,
            Some(id) => st.groups[&id].files_writable_by(st.user_id),
        }
}

fn query_i64(req: &Req, name: &str) -> Option<i64> {
    req.query.get(name).and_then(|v| v.parse().ok())
}

fn route(st: &mut State, base: &str, req: &Req) -> Reply {
    let segs: Vec<&str> = req.path.trim_start_matches('/').split('/').collect();
    match segs.as_slice() {
        ["blob", key] => blob(st, req, key),
        ["upload", upload_key] => upload(st, req, upload_key),
        ["dav", "zotero", ..] => dav(st, req),
        _ => {
            if req.headers.get("zotero-api-key").map(String::as_str) != Some(API_KEY) {
                return Reply::text(403, "Forbidden");
            }
            api(st, base, req, &segs)
        }
    }
}

fn api(st: &mut State, base: &str, req: &Req, segs: &[&str]) -> Reply {
    if let Some(pos) = st
        .inject_api_replies
        .iter()
        .position(|(needle, _)| req.path.contains(needle.as_str()))
    {
        let (_, reply) = st.inject_api_replies.remove(pos);
        return reply;
    }
    let mut reply = match segs {
        ["keys", "current"] => keys_current(st),
        ["users", user, "groups"] if user.parse::<i64>().ok() == Some(st.user_id) => {
            groups_list(st, req)
        }
        ["users", user, rest @ ..] if user.parse::<i64>().ok() == Some(st.user_id) => {
            library(st, base, req, None, rest)
        }
        ["groups", group, rest @ ..] => match group.parse::<i64>() {
            Ok(id) if st.groups.contains_key(&id) => library(st, base, req, Some(id), rest),
            _ => Reply::text(404, "no such group"),
        },
        _ => Reply::text(404, "not found"),
    };
    if reply.status == 200 {
        if let Some(pos) = st
            .extra_api_headers
            .iter()
            .position(|(needle, _, _)| req.path.contains(needle.as_str()))
        {
            let (_, name, value) = st.extra_api_headers.remove(pos);
            reply = reply.with_header(&name, &value);
        }
    }
    reply
}

fn keys_current(st: &State) -> Reply {
    Reply::json(
        200,
        &json!({
            "key": API_KEY,
            "userID": st.user_id,
            "username": "tester",
            "access": {
                "user": {
                    "library": true,
                    "files": st.files_access,
                    "notes": true,
                    "write": st.can_write
                },
                "groups": { "all": { "library": true, "write": st.can_write } }
            }
        }),
        None,
    )
}

fn groups_list(st: &State, req: &Req) -> Reply {
    if req.query.get("format").map(String::as_str) == Some("versions") {
        let mut versions = Map::new();
        for (id, group) in &st.groups {
            versions.insert(id.to_string(), json!(group.record_version));
        }
        return Reply::json(200, &Value::Object(versions), Some(st.user.version));
    }
    let list: Vec<Value> = st
        .groups
        .iter()
        .map(|(id, group)| {
            json!({
                "id": id,
                "version": group.record_version,
                "data": {
                    "id": id,
                    "version": group.record_version,
                    "name": group.name,
                    "owner": group.owner,
                    "admins": group.admins,
                    "members": group.members,
                    "libraryEditing": group.library_editing,
                    "fileEditing": group.file_editing
                }
            })
        })
        .collect();
    Reply::json(200, &Value::Array(list), Some(st.user.version))
}

fn library(st: &mut State, base: &str, req: &Req, group: Option<i64>, rest: &[&str]) -> Reply {
    match rest {
        ["items", key, "file"] => file_endpoint(st, base, req, group, key),
        ["items"] => objects(st, req, group, Kind::Item),
        ["collections"] => objects(st, req, group, Kind::Collection),
        ["deleted"] => deleted(st, req, group),
        _ => Reply::text(404, "not found"),
    }
}

fn deleted(st: &State, req: &Req, group: Option<i64>) -> Reply {
    let lib = lib_of(st, group);
    let since = query_i64(req, "since").unwrap_or(0);
    let items: Vec<&str> = lib
        .deleted_items
        .iter()
        .filter(|(_, version)| *version > since)
        .map(|(key, _)| key.as_str())
        .collect();
    let collections: Vec<&str> = lib
        .deleted_collections
        .iter()
        .filter(|(_, version)| *version > since)
        .map(|(key, _)| key.as_str())
        .collect();
    Reply::json(
        200,
        &json!({
            "collections": collections,
            "items": items,
            "searches": [],
            "tags": [],
            "settings": []
        }),
        Some(lib.version),
    )
}

fn objects(st: &mut State, req: &Req, group: Option<i64>, kind: Kind) -> Reply {
    match req.method.as_str() {
        "GET" => objects_get(st, req, group, kind),
        "POST" | "DELETE" => objects_write(st, req, group, kind),
        _ => Reply::text(405, "method not allowed"),
    }
}

fn objects_get(st: &State, req: &Req, group: Option<i64>, kind: Kind) -> Reply {
    let lib = lib_of(st, group);
    let table = lib.table(kind);
    if req.query.get("format").map(String::as_str) == Some("versions") {
        let since = query_i64(req, "since").unwrap_or(0);
        let with_trashed = req.query.get("includeTrashed").map(String::as_str) == Some("1");
        let mut versions = Map::new();
        for (key, (version, data)) in table {
            let trashed = data.get("deleted").and_then(Value::as_i64).unwrap_or(0) != 0;
            if *version > since && (kind == Kind::Collection || with_trashed || !trashed) {
                versions.insert(key.clone(), json!(*version));
            }
        }
        return Reply::json(200, &Value::Object(versions), Some(lib.version));
    }
    let wanted_param = match kind {
        Kind::Item => "itemKey",
        Kind::Collection => "collectionKey",
    };
    let wanted: HashSet<&str> = req
        .query
        .get(wanted_param)
        .map(|keys| keys.split(',').filter(|k| !k.is_empty()).collect())
        .unwrap_or_default();
    let list: Vec<Value> = table
        .iter()
        .filter(|(key, _)| wanted.contains(key.as_str()))
        .map(|(key, (version, data))| json!({ "key": key, "version": version, "data": data }))
        .collect();
    Reply::json(200, &Value::Array(list), Some(lib.version))
}

fn objects_write(st: &mut State, req: &Req, group: Option<i64>, kind: Kind) -> Reply {
    if !may_write(st, group) {
        return Reply::text(403, "Forbidden: this key may not write to this library");
    }
    if !st.before_write.is_empty() {
        let hook = st.before_write.remove(0);
        hook(&mut *st);
    }
    let current = lib_of(st, group).version;
    let sent = req
        .headers
        .get("if-unmodified-since-version")
        .and_then(|v| v.trim().parse::<i64>().ok());
    if sent != Some(current) {
        return Reply::text(412, "Library has been modified since specified version")
            .with_version(current);
    }

    if req.method == "DELETE" {
        let param = match kind {
            Kind::Item => "itemKey",
            Kind::Collection => "collectionKey",
        };
        let keys: Vec<String> = req
            .query
            .get(param)
            .map(|keys| {
                keys.split(',')
                    .filter(|k| !k.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let lib = lib_mut(st, group);
        lib.version += 1;
        let version = lib.version;
        for key in keys {
            if lib.table_mut(kind).remove(&key).is_some() {
                match kind {
                    Kind::Item => lib.deleted_items.push((key, version)),
                    Kind::Collection => lib.deleted_collections.push((key, version)),
                }
            }
        }
        return Reply::empty(204).with_version(version);
    }

    let payload: Vec<Map<String, Value>> = match serde_json::from_slice(&req.body) {
        Ok(payload) => payload,
        Err(_) => return Reply::text(400, "invalid JSON body"),
    };
    let lib = lib_mut(st, group);
    let next = lib.version + 1;
    let mut successful = Map::new();
    let mut failed = Map::new();
    let mut wrote = false;
    for (index, mut object) in payload.into_iter().enumerate() {
        let key = object
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let sent_version = object.get("version").and_then(Value::as_i64).unwrap_or(0);
        let table = lib.table_mut(kind);
        if let Some((existing, _)) = table.get(&key) {
            if *existing != sent_version {
                failed.insert(
                    index.to_string(),
                    json!({
                        "key": key,
                        "code": 412,
                        "message": format!("`{key}` has been modified since specified version")
                    }),
                );
                continue;
            }
        }
        wrote = true;
        // As on zotero.org, fields that are left out stay as they are, and `""` empties one.
        if let Some((_, stored)) = table.get(&key) {
            for (field, value) in stored {
                object.entry(field.clone()).or_insert_with(|| value.clone());
            }
        }
        object.retain(|_, value| value.as_str() != Some(""));
        object.insert("version".to_owned(), json!(next));
        table.insert(key.clone(), (next, object.clone()));
        successful.insert(
            index.to_string(),
            json!({ "key": key, "version": next, "data": object }),
        );
    }
    if wrote {
        lib.version = next;
    }
    let version = lib.version;
    Reply::json(
        200,
        &json!({ "successful": successful, "unchanged": {}, "failed": failed }),
        Some(version),
    )
}

fn file_endpoint(st: &mut State, base: &str, req: &Req, group: Option<i64>, key: &str) -> Reply {
    match req.method.as_str() {
        "GET" => {
            let lib = lib_of(st, group);
            if !lib.files.contains_key(key) {
                return Reply::text(404, "no file");
            }
            Reply::empty(302)
                .with_header("Location", &format!("{base}/blob/{key}"))
                .with_version(lib.version)
        }
        "POST" => file_post(st, base, req, group, key),
        _ => Reply::text(405, "method not allowed"),
    }
}

/// The two Zotero-hosted steps of a file upload: authorise (`md5=...`) and register (`upload=...`).
fn file_post(st: &mut State, base: &str, req: &Req, group: Option<i64>, key: &str) -> Reply {
    if !may_write_files(st, group) {
        return Reply::text(
            403,
            "Forbidden: this key may not change files in this library",
        );
    }
    let lib_version = lib_of(st, group).version;
    if !lib_of(st, group).items.contains_key(key) {
        return Reply::text(404, "no such item");
    }
    let form = parse_form(&String::from_utf8_lossy(&req.body));
    let existing_md5 = lib_of(st, group)
        .files
        .get(key)
        .map(|bytes| md5_bytes(bytes));
    let if_none_match = req.headers.get("if-none-match").cloned();
    let if_match = req.headers.get("if-match").cloned();
    if if_none_match.as_deref() == Some("*") && existing_md5.is_some() {
        return Reply::text(412, "the file already exists");
    }
    if let Some(expected) = if_match.as_deref() {
        if existing_md5.as_deref() != Some(expected) {
            return Reply::text(412, "the file changed on the server");
        }
    }

    if let Some(upload_key) = form.get("upload") {
        let Some(pending) = st.pending_uploads.remove(upload_key.as_str()) else {
            return Reply::text(400, "unknown upload key");
        };
        let Some(bytes) = st.uploaded.remove(upload_key.as_str()) else {
            return Reply::text(400, "nothing was uploaded for this key");
        };
        if md5_bytes(&bytes) != pending.md5 {
            return Reply::text(400, "the uploaded bytes do not match the announced md5");
        }
        let lib = lib_mut(st, group);
        lib.version += 1;
        let version = lib.version;
        lib.files.insert(key.to_owned(), bytes);
        if let Some((item_version, data)) = lib.items.get_mut(key) {
            *item_version = version;
            data.insert("version".to_owned(), json!(version));
            data.insert("md5".to_owned(), json!(pending.md5));
            data.insert("mtime".to_owned(), json!(pending.mtime));
        }
        return Reply::empty(204).with_version(version);
    }

    let Some(md5) = form.get("md5") else {
        return Reply::text(400, "md5 is required");
    };
    if existing_md5.as_deref() == Some(md5.as_str()) {
        return Reply::json(200, &json!({ "exists": 1 }), Some(lib_version));
    }
    let upload_key = format!("UPLOAD{}", st.next_upload);
    st.next_upload += 1;
    st.upload_auths.push(UploadAuth {
        group,
        key: key.to_owned(),
        md5: md5.clone(),
        filename: form.get("filename").cloned().unwrap_or_default(),
        filesize: form
            .get("filesize")
            .and_then(|v| v.parse().ok())
            .unwrap_or_default(),
        if_match,
        if_none_match,
    });
    st.pending_uploads.insert(
        upload_key.clone(),
        PendingUpload {
            md5: md5.clone(),
            mtime: form
                .get("mtime")
                .and_then(|v| v.parse().ok())
                .unwrap_or_default(),
        },
    );
    Reply::json(
        200,
        &json!({
            "url": format!("{base}/upload/{upload_key}"),
            "contentType": "application/octet-stream",
            "prefix": "",
            "suffix": "",
            "uploadKey": upload_key
        }),
        Some(lib_version),
    )
}

/// The redirect target of a file download. External host: it must never see the API key.
fn blob(st: &mut State, req: &Req, key: &str) -> Reply {
    if req.headers.contains_key("zotero-api-key") {
        st.key_leaks.push(req.path.clone());
        return Reply::text(400, "the API key was sent to an external host");
    }
    let bytes = st.user.files.get(key).cloned().or_else(|| {
        st.groups
            .values()
            .find_map(|group| group.lib.files.get(key).cloned())
    });
    match bytes {
        Some(bytes) => Reply {
            status: 200,
            headers: vec![(
                "Content-Type".to_owned(),
                "application/octet-stream".to_owned(),
            )],
            body: bytes,
        },
        None => Reply::text(404, "gone"),
    }
}

/// The external file upload host (step 2 of a file upload). It must never see the API key.
fn upload(st: &mut State, req: &Req, upload_key: &str) -> Reply {
    if req.headers.contains_key("zotero-api-key") {
        st.key_leaks.push(req.path.clone());
        return Reply::text(400, "the API key was sent to an external host");
    }
    if req.method != "POST" {
        return Reply::text(405, "method not allowed");
    }
    if !st.pending_uploads.contains_key(upload_key) {
        return Reply::text(404, "unknown upload key");
    }
    st.uploaded.insert(upload_key.to_owned(), req.body.clone());
    Reply::empty(201)
}

/// The WebDAV server. It must never see the API key.
fn dav(st: &mut State, req: &Req) -> Reply {
    if req.headers.contains_key("zotero-api-key") {
        st.key_leaks.push(req.path.clone());
    }
    // ada:secret
    if req.headers.get("authorization").map(String::as_str) != Some("Basic YWRhOnNlY3JldA==") {
        return Reply::text(401, "Unauthorized");
    }
    match req.method.as_str() {
        "PROPFIND" => {
            let files: String = st
                .dav
                .keys()
                .map(|path| format!("<d:response><d:href>{path}</d:href></d:response>"))
                .collect();
            Reply::text(207, &format!("<d:multistatus xmlns:d=\"DAV:\">{files}</d:multistatus>"))
        }
        "GET" => match st.dav.get(&req.path) {
            Some(data) => Reply {
                body: data.clone(),
                ..Reply::empty(200)
            },
            None => Reply::text(404, "not found"),
        },
        "PUT" => {
            st.dav.insert(req.path.clone(), req.body.clone());
            Reply::empty(201)
        }
        "DELETE" => match st.dav.remove(&req.path) {
            Some(_) => Reply::empty(204),
            None => Reply::text(404, "not found"),
        },
        _ => Reply::text(405, "method not allowed"),
    }
}

struct FakeZotero {
    base: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl FakeZotero {
    fn start() -> Self {
        let server = Server::http("127.0.0.1:0").expect("bind the fake zotero.org");
        let port = server.server_addr().to_ip().expect("ip address").port();
        let base = format!("http://127.0.0.1:{port}");
        let state = Arc::new(Mutex::new(State::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            let base = base.clone();
            std::thread::spawn(move || serve(server, state, stop, base))
        };
        Self {
            base,
            state,
            stop,
            worker: Some(worker),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut st)
    }

    /// Library version of My Library on the server.
    fn version(&self) -> i64 {
        self.with(|st| st.user.version)
    }

    fn before_next_write(&self, hook: impl FnOnce(&mut State) + Send + 'static) {
        self.with(|st| st.before_write.push(Box::new(hook)));
    }

    fn inject_next_reply(&self, path_substring: &str, reply: Reply) {
        self.with(|st| {
            st.inject_api_replies
                .push((path_substring.to_owned(), reply));
        });
    }

    fn inject_next_header(&self, path_substring: &str, name: &str, value: &str) {
        self.with(|st| {
            st.extra_api_headers.push((
                path_substring.to_owned(),
                name.to_owned(),
                value.to_owned(),
            ));
        });
    }

    fn log_len(&self) -> usize {
        self.with(|st| st.log.len())
    }

    fn log_since(&self, from: usize) -> Vec<Logged> {
        self.with(|st| st.log[from..].to_vec())
    }
}

impl Drop for FakeZotero {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn is_write(entry: &Logged) -> bool {
    entry.req.method == "POST" || entry.req.method == "DELETE"
}

/// Metadata writes (POST / DELETE of items or collections) to `library_path`, in order.
fn metadata_writes(log: &[Logged], library_path: &str) -> Vec<Logged> {
    log.iter()
        .filter(|l| is_write(l) && l.req.path == library_path)
        .cloned()
        .collect()
}

fn header(entry: &Logged, name: &str) -> Option<String> {
    entry.req.headers.get(name).cloned()
}

// =================================================================================================
// The engine's HTTP backend: real ureq sockets, every API call routed to the fake
// =================================================================================================

/// Sends the engine's requests over a real socket to the fake. Whatever API base the engine built
/// (zotero.org, or a `ZN_ZOTERO_API` set by a test running in parallel), the path is kept and the
/// host is replaced by the fake, so these tests never touch the network or another test's server.
/// URLs that already point at the fake (file redirects, upload hosts) are passed through.
struct LocalHttp {
    base: String,
    inner: UreqHttpBackend,
}

impl LocalHttp {
    fn new(base: &str) -> Self {
        Self {
            base: base.to_owned(),
            inner: UreqHttpBackend::zotero_api(),
        }
    }

    fn localize(&self, url: &str) -> String {
        if url.starts_with(&self.base) {
            return url.to_owned();
        }
        let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
        let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
        format!("{}{}", self.base, path)
    }
}

impl HttpBackend for LocalHttp {
    fn send(&self, mut req: HttpRequest) -> CoreResult<HttpResponse> {
        req.url = self.localize(&req.url);
        self.inner.send(req)
    }

    fn send_stream(
        &self,
        mut req: HttpRequest,
        body: &mut dyn std::io::Read,
        content_length: u64,
    ) -> CoreResult<HttpResponse> {
        req.url = self.localize(&req.url);
        self.inner.send_stream(req, body, content_length)
    }

    fn receive_stream(
        &self,
        mut req: HttpRequest,
        sink: &mut dyn std::io::Write,
    ) -> CoreResult<HttpResponse> {
        req.url = self.localize(&req.url);
        self.inner.receive_stream(req, sink)
    }
}

// =================================================================================================
// Test helpers
// =================================================================================================

fn sync_config() -> ZoteroSyncConfig {
    ZoteroSyncConfig {
        api_key: API_KEY.to_owned(),
        user_id: USER_ID.to_string(),
        username: "tester".to_owned(),
        files: FilesMode::Sync,
        ..Default::default()
    }
}

/// A temp library + the fake + the app's sync entry point. Fields drop in order: the library
/// connection closes before its folder is removed.
struct Env {
    manager: ServicesManager,
    http: LocalHttp,
    fake: FakeZotero,
    db: RusqliteBackend,
    db_path: String,
    fixture: TempLibraryFixture,
}

impl Env {
    fn new(label: &str) -> Self {
        Self::on(label, FakeZotero::start())
    }

    /// Another computer: its own library, synced with the server at `base`.
    fn second(label: &str, base: &str) -> Self {
        let mut env = Self::new(label);
        env.http = LocalHttp::new(base);
        env
    }

    fn on(label: &str, fake: FakeZotero) -> Self {
        let fixture = TempLibraryFixture::empty(label).expect("create temp library");
        let db = fixture.open_db().expect("open temp library");
        let db_path = fixture.db_path_str().expect("db path").to_owned();
        let http = LocalHttp::new(&fake.base);
        Self {
            manager: ServicesManager::new(),
            http,
            fake,
            db,
            db_path,
            fixture,
        }
    }

    fn try_sync(&self) -> anyhow::Result<FullSyncSummary> {
        self.manager.sync_zotero_with_http(
            &self.db,
            Some(self.db_path.as_str()),
            &sync_config(),
            &self.http,
        )
    }

    fn sync(&self) -> FullSyncSummary {
        self.try_sync().expect("zotero sync should succeed")
    }

    fn sync_with(&self, config: &ZoteroSyncConfig) -> FullSyncSummary {
        self.manager
            .sync_zotero_with_http(&self.db, Some(self.db_path.as_str()), config, &self.http)
            .expect("zotero sync should succeed")
    }
}

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected a JSON object, got {other}"),
    }
}

fn count(db: &dyn SqlBackend, sql: &str) -> i64 {
    db.query_rows(sql, &[])
        .expect("count query")
        .first()
        .and_then(|row| row.get_i64("n"))
        .expect("count column n")
}

fn text_of(db: &dyn SqlBackend, sql: &str, param: &str, column: &str) -> Option<String> {
    db.query_rows(sql, &[SqlValue::Text(param.to_owned())])
        .expect("text query")
        .first()
        .and_then(|row| row.get_str(column).map(str::to_owned))
}

fn title_of(db: &dyn SqlBackend, key: &str) -> Option<String> {
    get_item_detail(db, key)
        .expect("read item")
        .and_then(|detail| {
            detail
                .data
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
}

fn attachment_path(db: &dyn SqlBackend, key: &str) -> Option<String> {
    text_of(
        db,
        "SELECT path FROM attachments WHERE item_key = ?",
        key,
        "path",
    )
}

fn item_library(db: &dyn SqlBackend, key: &str) -> Option<i64> {
    db.query_rows(
        "SELECT library_id FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )
    .expect("library query")
    .first()
    .and_then(|row| row.get_i64("library_id"))
}

fn local_item_version(db: &dyn SqlBackend, key: &str) -> Option<i64> {
    db.query_rows(
        "SELECT version FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )
    .expect("version query")
    .first()
    .and_then(|row| row.get_i64("version"))
}

fn patch_title_at(db: &dyn SqlBackend, key: &str, title: &str, at: &str) {
    let mut patch = Map::new();
    patch.insert("title".to_owned(), json!(title));
    patch_item_at(db, key, &patch, Some(at)).expect("edit item locally");
}

fn create_local_item(db: &dyn SqlBackend, key: &str, library: i64, fields: Value, at: &str) {
    create_item(
        db,
        &obj(fields),
        Some(library),
        CreateItemOptions {
            key: Some(key.to_owned()),
            now_iso: Some(at.to_owned()),
        },
    )
    .expect("create local item");
}

/// A child attachment whose file already sits at `path` (where the app stores imported files).
fn create_local_attachment(
    db: &dyn SqlBackend,
    key: &str,
    parent: &str,
    library: i64,
    filename: &str,
    path: &Path,
) {
    create_local_item(
        db,
        key,
        library,
        json!({
            "itemType": "attachment",
            "parentItem": parent,
            "linkMode": "imported_file",
            "contentType": "text/plain",
            "filename": filename,
            "title": filename
        }),
        "2026-05-01T09:00:01Z",
    );
    db.execute(
        "UPDATE attachments SET path = ? WHERE item_key = ?",
        &[
            SqlValue::Text(path.to_string_lossy().into_owned()),
            SqlValue::Text(key.to_owned()),
        ],
    )
    .expect("record the attachment path");
}

// =================================================================================================
// My Library: download
// =================================================================================================

#[test]
fn download_pulls_collections_items_attachment_files_and_later_changes() {
    let env = Env::new("web-sync-download");
    let file_bytes = b"stored on zotero.org".to_vec();
    env.fake.with(|st| {
        st.user.put_collection("COLL0001", "Cloud collection");
        st.user.put_item(
            "PAPER001",
            json!({
                "itemType": "journalArticle",
                "title": "Pulled over HTTP",
                "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Lovelace"}],
                "date": "2026-01-15",
                "collections": ["COLL0001"],
                "tags": [{"tag": "cloud"}],
                "dateModified": "2026-02-01T10:00:00Z"
            }),
        );
        st.user.put_item(
            "ATTACH01",
            json!({
                "itemType": "attachment",
                "parentItem": "PAPER001",
                "linkMode": "imported_file",
                "contentType": "text/plain",
                "filename": "notes.txt",
                "title": "notes.txt",
                "md5": md5_bytes(&file_bytes),
                "dateModified": "2026-02-01T10:00:01Z"
            }),
        );
        st.user.put_file("ATTACH01", &file_bytes);
        // The server announces a checksum that does not match the bytes it serves.
        st.user.put_item(
            "BADSUM01",
            json!({
                "itemType": "attachment",
                "parentItem": "PAPER001",
                "linkMode": "imported_file",
                "contentType": "text/plain",
                "filename": "wrong.txt",
                "title": "wrong.txt",
                "md5": "0123456789abcdef0123456789abcdef",
                "dateModified": "2026-02-01T10:00:02Z"
            }),
        );
        st.user.put_file(
            "BADSUM01",
            b"bytes that do not match the announced checksum",
        );
    });
    let v0 = env.fake.version();

    // --- First sync: everything arrives -------------------------------------------------------
    let first = env.sync();
    assert_eq!(first.pulled_items, 4, "1 collection + 3 items: {first:?}");
    assert_eq!(first.pushed_items, 0, "{first:?}");
    assert_eq!(first.library_version, v0, "{first:?}");
    assert_eq!(
        first.files_downloaded, 1,
        "only the file with a good checksum: {first:?}"
    );
    assert!(first.conflicts.is_empty(), "{first:?}");

    assert_eq!(
        text_of(
            &env.db,
            "SELECT name FROM collections WHERE key = ?",
            "COLL0001",
            "name"
        )
        .as_deref(),
        Some("Cloud collection")
    );
    let paper = get_item_detail(&env.db, "PAPER001")
        .expect("read pulled item")
        .expect("PAPER001 exists locally");
    assert_eq!(
        paper.data.get("title").and_then(Value::as_str),
        Some("Pulled over HTTP")
    );
    assert_eq!(paper.collections, vec!["COLL0001".to_owned()]);
    assert_eq!(paper.tags.len(), 1, "the tag arrives with the item");

    let downloaded = attachment_path(&env.db, "ATTACH01").expect("the downloaded file has a path");
    assert_eq!(
        fs::read(&downloaded).expect("read downloaded file"),
        file_bytes
    );
    assert!(
        attachment_path(&env.db, "BADSUM01").is_none(),
        "a file that fails its checksum is not recorded"
    );
    assert!(
        !env.fixture
            .dir
            .join("storage")
            .join("BADSUM01")
            .join("wrong.txt")
            .exists(),
        "a file that fails its checksum is not kept"
    );

    // What went over the wire: the key is checked first, with the right headers; nothing wrote.
    let log = env.fake.log_since(0);
    let key_check = log
        .iter()
        .find(|l| l.req.path == "/keys/current")
        .expect("the API key is validated");
    assert_eq!(
        header(key_check, "zotero-api-key").as_deref(),
        Some(API_KEY)
    );
    assert_eq!(
        header(key_check, "zotero-api-version").as_deref(),
        Some("3")
    );
    assert!(
        log.iter().all(|l| l.req.method == "GET"),
        "a pull never writes"
    );
    assert!(
        log.iter().any(|l| l.req.path == "/blob/ATTACH01"),
        "the file redirect was followed"
    );
    assert!(
        env.fake.with(|st| st.key_leaks.is_empty()),
        "the API key must not reach the file host"
    );

    // --- Second sync: nothing changed, so nothing is refetched ---------------------------------
    let mark = env.fake.log_len();
    let second = env.sync();
    assert_eq!(second.pulled_items, 0, "{second:?}");
    assert_eq!(second.pushed_items, 0, "{second:?}");
    assert_eq!(second.library_version, v0, "{second:?}");
    let log = env.fake.log_since(mark);
    let listing = log
        .iter()
        .find(|l| {
            l.req.path == "/users/42/items"
                && l.req.query.get("format").map(String::as_str) == Some("versions")
        })
        .expect("the incremental version listing");
    assert_eq!(
        listing.req.query.get("since"),
        Some(&v0.to_string()),
        "an incremental pull asks only for changes since the last version"
    );
    assert!(
        !log.iter().any(|l| l.req.query.contains_key("itemKey")),
        "an unchanged library fetches no items"
    );

    // --- Third sync: a remote edit and a remote delete -----------------------------------------
    env.fake.with(|st| {
        st.user.put_item(
            "PAPER001",
            json!({
                "itemType": "journalArticle",
                "title": "Edited on another device",
                "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Lovelace"}],
                "date": "2026-01-15",
                "collections": ["COLL0001"],
                "tags": [{"tag": "cloud"}],
                "dateModified": "2026-03-01T09:00:00Z"
            }),
        );
        st.user.remove_item("ATTACH01");
    });
    let third = env.sync();
    assert_eq!(third.pulled_items, 1, "{third:?}");
    assert_eq!(
        title_of(&env.db, "PAPER001").as_deref(),
        Some("Edited on another device")
    );
    assert!(
        get_item_detail(&env.db, "ATTACH01")
            .expect("read deleted item")
            .is_none(),
        "an item deleted on zotero.org is deleted locally"
    );
}

// =================================================================================================
// My Library: push
// =================================================================================================

#[test]
fn push_sends_local_creates_edits_and_deletes_with_version_guards() {
    let env = Env::new("web-sync-push");
    env.fake.with(|st| {
        st.user.put_item(
            "REM00001",
            json!({"title": "Remote original", "dateModified": "2026-01-10T08:00:00Z"}),
        );
        st.user.put_item(
            "REM00002",
            json!({"title": "Remote to delete", "dateModified": "2026-01-10T08:00:00Z"}),
        );
    });
    let first = env.sync();
    assert_eq!(first.pulled_items, 2, "{first:?}");
    let rem1_version = env.fake.with(|st| st.user.items["REM00001"].0);

    patch_title_at(
        &env.db,
        "REM00001",
        "Edited locally",
        "2026-02-01T12:00:00Z",
    );
    create_local_item(
        &env.db,
        "LOC00001",
        1,
        json!({"itemType": "conferencePaper", "title": "Authored locally", "date": "2026"}),
        "2026-02-01T12:30:00Z",
    );
    env.db
        .execute(
            "DELETE FROM items WHERE key = ?",
            &[SqlValue::Text("REM00002".to_owned())],
        )
        .expect("delete locally");

    let before = env.fake.version();
    let mark = env.fake.log_len();
    let second = env.sync();
    assert_eq!(second.pushed_items, 3, "edit + create + delete: {second:?}");
    assert_eq!(second.pulled_items, 0, "{second:?}");
    assert_eq!(second.library_version, before + 2, "{second:?}");
    assert!(second.conflicts.is_empty(), "{second:?}");

    // The server has the changes.
    env.fake.with(|st| {
        assert_eq!(
            st.user.title("LOC00001").as_deref(),
            Some("Authored locally")
        );
        assert_eq!(st.user.title("REM00001").as_deref(), Some("Edited locally"));
        assert!(!st.user.items.contains_key("REM00002"));
        assert!(
            st.user
                .deleted_items
                .iter()
                .any(|(key, _)| key == "REM00002"),
            "the delete reached the server"
        );
    });

    // The wire: one batched POST, then the DELETE, each guarded by the library version it saw.
    let log = env.fake.log_since(mark);
    let writes = metadata_writes(&log, "/users/42/items");
    assert_eq!(writes.len(), 2, "one POST and one DELETE");
    assert_eq!(writes[0].req.method, "POST");
    assert_eq!(writes[1].req.method, "DELETE");
    assert_eq!(
        header(&writes[0], "if-unmodified-since-version"),
        Some(before.to_string())
    );
    assert_eq!(
        header(&writes[1], "if-unmodified-since-version"),
        Some((before + 1).to_string())
    );
    assert!(
        header(&writes[0], "zotero-write-token").is_some_and(|token| !token.is_empty()),
        "writes carry a write token"
    );
    assert_eq!(
        writes[1].req.query.get("itemKey").map(String::as_str),
        Some("REM00002")
    );
    let posted: Vec<Value> = serde_json::from_slice(&writes[0].req.body).expect("POST body");
    let posted_version = |key: &str| {
        posted
            .iter()
            .find(|o| o.get("key").and_then(Value::as_str) == Some(key))
            .and_then(|o| o.get("version"))
            .and_then(Value::as_i64)
    };
    assert_eq!(
        posted_version("REM00001"),
        Some(rem1_version),
        "an edit carries the version it was based on"
    );
    assert_eq!(
        posted_version("LOC00001"),
        Some(0),
        "a new item has version 0"
    );

    // Local bookkeeping: the outbox is empty and local versions match the server's.
    assert_eq!(count(&env.db, "SELECT count(*) AS n FROM sync_outbox"), 0);
    assert!(get_item_detail(&env.db, "REM00002")
        .expect("read deleted item")
        .is_none());
    assert_eq!(
        local_item_version(&env.db, "LOC00001"),
        Some(env.fake.with(|st| st.user.items["LOC00001"].0))
    );

    // Syncing again writes nothing.
    let mark = env.fake.log_len();
    let third = env.sync();
    assert_eq!(third.pushed_items, 0, "{third:?}");
    assert!(
        env.fake.log_since(mark).iter().all(|l| !is_write(l)),
        "nothing is pending, so nothing is written"
    );
}

#[test]
fn a_read_only_key_pulls_but_never_pushes() {
    let env = Env::new("web-sync-read-only-key");
    env.fake.with(|st| {
        st.can_write = false;
        st.user.put_item(
            "REM00001",
            json!({"title": "Remote", "dateModified": "2026-01-10T08:00:00Z"}),
        );
    });
    create_local_item(
        &env.db,
        "LOC00001",
        1,
        json!({"itemType": "journalArticle", "title": "Local only"}),
        "2026-02-01T12:30:00Z",
    );

    let summary = env.sync();
    assert_eq!(summary.pulled_items, 1, "{summary:?}");
    assert_eq!(summary.pushed_items, 0, "{summary:?}");
    assert!(
        env.fake.log_since(0).iter().all(|l| !is_write(l)),
        "a read-only key sends no writes"
    );
    assert!(
        count(&env.db, "SELECT count(*) AS n FROM sync_outbox") >= 1,
        "the local change stays pending for when the key allows writing"
    );
    assert!(env.fake.with(|st| st.user.title("LOC00001").is_none()));
}

#[test]
fn a_rejected_api_key_fails_the_sync_with_a_clear_message() {
    let env = Env::new("web-sync-bad-key");
    let mut cfg = sync_config();
    cfg.api_key = "not-the-right-key".to_owned();
    let err = env
        .manager
        .sync_zotero_with_http(&env.db, Some(env.db_path.as_str()), &cfg, &env.http)
        .expect_err("a wrong key must not sync");
    let message = err.to_string();
    assert!(
        message.contains("rejected that API key"),
        "unexpected message: {message}"
    );
    assert!(
        env.fake
            .log_since(0)
            .iter()
            .all(|l| l.req.path == "/keys/current"),
        "nothing but the key check is sent with a rejected key"
    );
}

// =================================================================================================
// My Library: conflicts
// =================================================================================================

#[test]
fn conflicts_are_surfaced_and_the_newer_side_wins() {
    let env = Env::new("web-sync-conflict");
    env.fake.with(|st| {
        for key in ["CONF0001", "CONF0002"] {
            st.user.put_item(
                key,
                json!({
                    "itemType": "book",
                    "title": "Shared original",
                    "dateModified": "2026-01-10T08:00:00Z"
                }),
            );
        }
    });
    env.sync();

    // Both items are edited here and on the server. CONF0001: the server edit is newer.
    // CONF0002: the local edit is newer.
    patch_title_at(&env.db, "CONF0001", "Local edit A", "2026-02-01T12:00:00Z");
    patch_title_at(&env.db, "CONF0002", "Local edit B", "2026-02-03T12:00:00Z");
    env.fake.with(|st| {
        for (key, title) in [("CONF0001", "Remote edit A"), ("CONF0002", "Remote edit B")] {
            st.user.put_item(
                key,
                json!({
                    "itemType": "book",
                    "title": title,
                    "dateModified": "2026-02-02T09:00:00Z"
                }),
            );
        }
    });

    let summary = env.sync();
    assert_eq!(summary.conflicts.len(), 2, "{summary:?}");
    assert_eq!(
        summary.pulled_items, 1,
        "only the newer remote edit is applied: {summary:?}"
    );
    assert_eq!(
        summary.pushed_items, 1,
        "only the newer local edit is pushed: {summary:?}"
    );
    for key in ["CONF0001", "CONF0002"] {
        let conflict = summary
            .conflicts
            .iter()
            .find(|c| c.item_key == key)
            .unwrap_or_else(|| panic!("no conflict for {key}: {summary:?}"));
        assert_eq!(conflict.id, format!("conflict:{key}"));
        assert!(
            conflict.diff_summary.contains("title"),
            "the conflict names the field that differs: {conflict:?}"
        );
    }
    let a = summary
        .conflicts
        .iter()
        .find(|c| c.item_key == "CONF0001")
        .expect("conflict for CONF0001");
    assert_eq!(a.local_modified, "2026-02-01T12:00:00Z");
    assert_eq!(a.remote_modified, "2026-02-02T09:00:00Z");
    assert_eq!(
        env.manager.sync_conflicts().len(),
        2,
        "the app's conflict queue holds both"
    );

    // Newer remote edit replaced the local one; newer local edit replaced the remote one.
    assert_eq!(
        title_of(&env.db, "CONF0001").as_deref(),
        Some("Remote edit A")
    );
    assert_eq!(
        title_of(&env.db, "CONF0002").as_deref(),
        Some("Local edit B")
    );
    assert_eq!(
        env.fake.with(|st| st.user.title("CONF0001")).as_deref(),
        Some("Remote edit A"),
        "the older local edit was not pushed over the newer remote edit"
    );
    assert_eq!(
        env.fake.with(|st| st.user.title("CONF0002")).as_deref(),
        Some("Local edit B"),
        "the newer local edit was pushed"
    );

    // The user then resolves both from the queue.
    let remote_a = env.fake.with(|st| st.user.items["CONF0001"].1.clone());
    let kept_remote = env
        .manager
        .resolve_sync_conflict(
            "conflict:CONF0001",
            ConflictResolution::KeepRemote,
            Some(&env.db),
            Some(&remote_a),
        )
        .expect("keep the remote version");
    assert_eq!(kept_remote.resolution, ConflictResolution::KeepRemote);
    let kept_local = env
        .manager
        .resolve_sync_conflict(
            "conflict:CONF0002",
            ConflictResolution::KeepLocal,
            Some(&env.db),
            None,
        )
        .expect("keep the local version");
    assert_eq!(kept_local.resolution, ConflictResolution::KeepLocal);
    assert!(env.manager.sync_conflicts().is_empty());
    assert_eq!(
        title_of(&env.db, "CONF0001").as_deref(),
        Some("Remote edit A")
    );
    assert_eq!(
        title_of(&env.db, "CONF0002").as_deref(),
        Some("Local edit B")
    );
}

// =================================================================================================
// My Library: 412 (the library moved while pushing)
// =================================================================================================

#[test]
fn a_412_on_push_pulls_the_new_changes_and_retries_once() {
    let env = Env::new("web-sync-412");
    env.fake.with(|st| {
        st.user.put_item(
            "REM00001",
            json!({"title": "Remote seed", "dateModified": "2026-01-10T08:00:00Z"}),
        );
    });
    env.sync();
    create_local_item(
        &env.db,
        "LOC00001",
        1,
        json!({"itemType": "journalArticle", "title": "Pushed after a retry"}),
        "2026-02-01T12:30:00Z",
    );

    // Another device writes between our pull and our push.
    env.fake.before_next_write(|st| {
        st.user.put_item(
            "CONC0001",
            json!({"title": "Added by another device", "dateModified": "2026-02-02T09:00:00Z"}),
        );
    });
    let before = env.fake.version();
    let mark = env.fake.log_len();

    let summary = env.sync();
    assert_eq!(
        summary.pulled_items, 1,
        "the concurrent item arrives on the re-pull: {summary:?}"
    );
    assert_eq!(summary.pushed_items, 1, "the retry succeeds: {summary:?}");
    assert_eq!(summary.library_version, before + 2, "{summary:?}");
    assert!(summary.conflicts.is_empty(), "{summary:?}");

    assert_eq!(
        title_of(&env.db, "CONC0001").as_deref(),
        Some("Added by another device")
    );
    assert_eq!(
        env.fake.with(|st| st.user.title("LOC00001")).as_deref(),
        Some("Pushed after a retry")
    );
    assert_eq!(count(&env.db, "SELECT count(*) AS n FROM sync_outbox"), 0);

    let log = env.fake.log_since(mark);
    let posts: Vec<Logged> = metadata_writes(&log, "/users/42/items")
        .into_iter()
        .filter(|l| l.req.method == "POST")
        .collect();
    assert_eq!(posts.len(), 2, "the push is attempted twice, no more");
    assert_eq!(posts[0].status, 412);
    assert_eq!(posts[1].status, 200);
    assert_eq!(
        header(&posts[0], "if-unmodified-since-version"),
        Some(before.to_string())
    );
    assert_eq!(
        header(&posts[1], "if-unmodified-since-version"),
        Some((before + 1).to_string()),
        "the retry uses the version the re-pull ended at"
    );
}

// =================================================================================================
// My Library: file upload
// =================================================================================================

#[test]
fn attachment_files_are_uploaded_once_and_replaced_when_they_change() {
    let env = Env::new("web-sync-upload");
    let folder = env.fixture.dir.join("storage").join("ATTUP001");
    fs::create_dir_all(&folder).expect("create the attachment folder");
    let file_path = folder.join("draft.txt");
    let first_draft = b"first draft".to_vec();
    fs::write(&file_path, &first_draft).expect("write the first draft");

    create_local_item(
        &env.db,
        "PARENT01",
        1,
        json!({"itemType": "journalArticle", "title": "A paper with a draft"}),
        "2026-05-01T09:00:00Z",
    );
    create_local_attachment(&env.db, "ATTUP001", "PARENT01", 1, "draft.txt", &file_path);

    // --- New file: the item is pushed, then the file is uploaded -------------------------------
    let first = env.sync();
    assert_eq!(first.pushed_items, 2, "parent + attachment: {first:?}");
    assert_eq!(first.files_uploaded, 1, "{first:?}");
    env.fake.with(|st| {
        assert_eq!(
            st.user.files.get("ATTUP001"),
            Some(&first_draft),
            "the server holds the uploaded bytes"
        );
        assert_eq!(
            st.user.items["ATTUP001"]
                .1
                .get("md5")
                .and_then(Value::as_str),
            Some(md5_bytes(&first_draft).as_str()),
            "the server item records the file's md5"
        );
        assert_eq!(st.upload_auths.len(), 1);
        let auth = &st.upload_auths[0];
        assert_eq!(auth.group, None);
        assert_eq!(auth.key, "ATTUP001");
        assert_eq!(auth.filename, "draft.txt");
        assert_eq!(auth.filesize, first_draft.len() as u64);
        assert_eq!(auth.md5, md5_bytes(&first_draft));
        assert_eq!(
            auth.if_none_match.as_deref(),
            Some("*"),
            "a new file must not replace one"
        );
        assert_eq!(auth.if_match, None);
        assert!(
            st.key_leaks.is_empty(),
            "the API key must not reach the upload host"
        );
    });
    assert_eq!(
        text_of(
            &env.db,
            "SELECT json_extract(data, '$.md5') AS md5 FROM items WHERE key = ?",
            "ATTUP001",
            "md5"
        )
        .as_deref(),
        Some(md5_bytes(&first_draft).as_str()),
        "the local item records the uploaded file's md5"
    );

    // --- Unchanged: the file is not uploaded again ---------------------------------------------
    let second = env.sync();
    assert_eq!(second.files_uploaded, 0, "{second:?}");
    assert_eq!(env.fake.with(|st| st.upload_auths.len()), 1);
    assert_eq!(fs::read(&file_path).expect("read local file"), first_draft);

    // --- Changed locally: the file replaces the server's, guarded by If-Match ------------------
    let second_draft = b"second draft with more words in it".to_vec();
    fs::write(&file_path, &second_draft).expect("write the second draft");
    let third = env.sync();
    assert_eq!(third.files_uploaded, 1, "{third:?}");
    env.fake.with(|st| {
        assert_eq!(st.user.files.get("ATTUP001"), Some(&second_draft));
        assert_eq!(
            st.user.items["ATTUP001"]
                .1
                .get("md5")
                .and_then(Value::as_str),
            Some(md5_bytes(&second_draft).as_str())
        );
        assert_eq!(st.upload_auths.len(), 2);
        let auth = &st.upload_auths[1];
        assert_eq!(
            auth.if_match,
            Some(md5_bytes(&first_draft)),
            "a replacement names the file it replaces"
        );
        assert_eq!(auth.if_none_match, None);
        assert!(st.key_leaks.is_empty());
    });
}

/// The key allows everything in all three syncs; only the settings change.
#[test]
fn the_sync_settings_decide_what_is_sent_and_which_files_move() {
    let env = Env::new("web-sync-settings");
    let folder = env.fixture.dir.join("storage").join("ATTUP001");
    fs::create_dir_all(&folder).expect("create the attachment folder");
    let file_path = folder.join("draft.txt");
    fs::write(&file_path, b"draft").expect("write the draft");
    create_local_item(
        &env.db,
        "PARENT01",
        1,
        json!({"itemType": "journalArticle", "title": "A paper with a draft"}),
        "2026-05-01T09:00:00Z",
    );
    create_local_attachment(&env.db, "ATTUP001", "PARENT01", 1, "draft.txt", &file_path);
    env.fake.with(|st| {
        st.user.put_item(
            "ATTDOWN1",
            json!({
                "itemType": "attachment",
                "linkMode": "imported_file",
                "contentType": "text/plain",
                "filename": "remote.txt",
                "md5": md5_bytes(b"remote"),
            }),
        );
        st.user.put_file("ATTDOWN1", b"remote");
    });
    let file_requests = |from: usize| {
        env.fake
            .log_since(from)
            .iter()
            .filter(|l| l.req.path.ends_with("/file"))
            .count()
    };

    // "Send changes" off: even "Download and upload" sends nothing, and files still arrive.
    let receive_only = env.sync_with(&ZoteroSyncConfig {
        push: false,
        files: FilesMode::Sync,
        ..sync_config()
    });
    assert_eq!(receive_only.pushed_items, 0, "{receive_only:?}");
    assert_eq!(receive_only.files_uploaded, 0, "{receive_only:?}");
    assert_eq!(receive_only.files_downloaded, 1, "{receive_only:?}");
    assert!(
        env.fake.log_since(0).iter().all(|l| !is_write(l)),
        "nothing is sent while sending changes is off"
    );

    // "Don't sync files": the items are sent, no file is asked for or sent.
    let downloaded = attachment_path(&env.db, "ATTDOWN1").expect("the downloaded file's path");
    fs::remove_file(&downloaded).expect("remove the downloaded file");
    let mark = env.fake.log_len();
    let no_files = env.sync_with(&ZoteroSyncConfig {
        files: FilesMode::Off,
        ..sync_config()
    });
    assert_eq!(no_files.pushed_items, 2, "{no_files:?}");
    assert_eq!(file_requests(mark), 0, "no file request");

    // "Download only": the missing file arrives, the new and the edited file stay here.
    let download_only = env.sync_with(&ZoteroSyncConfig {
        files: FilesMode::Download,
        ..sync_config()
    });
    assert_eq!(download_only.files_downloaded, 1, "{download_only:?}");
    fs::write(&downloaded, b"edited here").expect("edit the downloaded file");
    let after_edit = env.sync_with(&ZoteroSyncConfig {
        files: FilesMode::Download,
        ..sync_config()
    });
    assert_eq!(after_edit.files_uploaded, 0, "{after_edit:?}");
    assert_eq!(env.fake.with(|st| st.upload_auths.len()), 0);

    // "Download and upload": both files are sent.
    let both_ways = env.sync_with(&sync_config());
    assert_eq!(both_ways.files_uploaded, 2, "{both_ways:?}");
}

#[test]
fn a_file_that_is_too_large_is_named_as_the_reason() {
    struct Large<'a>(&'a LocalHttp);
    impl HttpBackend for Large<'_> {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            if req.url.contains("/ATTDOWN1/file") {
                return Err(CoreError::Unsupported("the file is larger than 1024 MB".to_owned()));
            }
            self.0.send(req)
        }
    }
    let env = Env::new("web-sync-large-file");
    env.fake.with(|st| {
        for key in ["ATTDOWN1", "ATTDOWN2"] {
            st.user.put_item(
                key,
                json!({
                    "itemType": "attachment",
                    "linkMode": "imported_file",
                    "contentType": "text/plain",
                    "filename": "remote.txt",
                    "md5": md5_bytes(b"remote"),
                }),
            );
        }
        st.user.put_file("ATTDOWN2", b"remote");
    });
    let summary = env
        .manager
        .sync_zotero_with_http(&env.db, Some(env.db_path.as_str()), &sync_config(), &Large(&env.http))
        .expect("the rest syncs");
    assert_eq!((summary.files_downloaded, summary.files_failed), (1, 1), "{summary:?}");
    assert_eq!(summary.files_too_large, 1);
    assert!(summary.message.contains("1 larger than 1 GB"), "{}", summary.message);
}

// =================================================================================================
// My Library: files on a WebDAV server
// =================================================================================================

fn webdav_config(fake: &FakeZotero, password: &str) -> ZoteroSyncConfig {
    ZoteroSyncConfig {
        webdav_url: Some(format!("{}/dav", fake.base)),
        webdav_user: Some("ada".to_owned()),
        webdav_pass: Some(password.to_owned()),
        ..sync_config()
    }
}

#[test]
fn two_computers_share_files_through_webdav() {
    let one = Env::new("web-sync-webdav-one");
    let two = Env::second("web-sync-webdav-two", &one.fake.base);
    // WebDAV does not need the key's file access, which is about zotero.org's storage.
    one.fake.with(|st| st.files_access = false);
    let config = webdav_config(&one.fake, "secret");
    let folder = one.fixture.dir.join("storage").join("ATTUP234");
    fs::create_dir_all(&folder).expect("create the attachment folder");
    let file_one = folder.join("draft.txt");
    fs::write(&file_one, b"first draft").expect("write the draft");
    create_local_item(
        &one.db,
        "PARENT01",
        1,
        json!({"itemType": "journalArticle", "title": "A paper with a draft"}),
        "2026-05-01T09:00:00Z",
    );
    create_local_attachment(&one.db, "ATTUP234", "PARENT01", 1, "draft.txt", &file_one);

    // One sync sends the items, the file, and what zotero.org has to know about the file.
    let sent = one.sync_with(&config);
    assert_eq!((sent.files_uploaded, sent.files_failed), (1, 0), "{sent:?}");
    assert!(sent.attachment_errors.is_empty(), "{sent:?}");
    let md5_on_server = |st: &mut State| st.user.items["ATTUP234"].1["md5"].clone();
    assert_eq!(one.fake.with(md5_on_server), json!(md5_bytes(b"first draft")));
    assert_eq!(count(&one.db, "SELECT count(*) AS n FROM sync_outbox"), 0);

    let received = two.sync_with(&config);
    assert_eq!((received.files_downloaded, received.files_failed), (1, 0), "{received:?}");
    let file_two = attachment_path(&two.db, "ATTUP234").expect("the downloaded file's path");
    assert_eq!(fs::read(&file_two).expect("read it"), b"first draft");

    // An edit on the second computer comes back to the first.
    fs::write(&file_two, b"second draft").expect("edit the file");
    assert_eq!(two.sync_with(&config).files_uploaded, 1);
    assert_eq!(one.sync_with(&config).files_downloaded, 1);
    assert_eq!(fs::read(&file_one).expect("read it"), b"second draft");

    // Nothing is left to do, and zotero.org never got a file request or the server the key.
    let mark = one.fake.log_len();
    for env in [&one, &two] {
        let idle = env.sync_with(&config);
        assert_eq!((idle.files_uploaded, idle.files_downloaded, idle.pushed_items), (0, 0, 0), "{idle:?}");
    }
    assert!(one.fake.log_since(mark).iter().all(|l| !is_write(l) && l.req.method != "PUT"));
    assert!(one.fake.log_since(0).iter().all(|l| !l.req.path.ends_with("/file")));
    assert!(one.fake.with(|st| st.key_leaks.is_empty()));
}

#[test]
fn a_webdav_server_that_refuses_the_login_is_named_and_items_still_sync() {
    let env = Env::new("web-sync-webdav-login");
    env.fake.with(|st| {
        st.user.put_item("REM00001", json!({"title": "Remote"}));
    });
    let summary = env.sync_with(&webdav_config(&env.fake, "wrong"));
    assert_eq!(summary.pulled_items, 1, "{summary:?}");
    let error = summary.webdav_error.expect("the problem is reported");
    assert!(error.contains("user name or password"), "{error}");
    assert!(summary.message.contains(&error), "{}", summary.message);
    let to_webdav = |l: &Logged| l.req.path.starts_with("/dav/");
    assert_eq!(env.fake.log_since(0).iter().filter(|l| to_webdav(l)).count(), 1);
    assert!(env.fake.log_since(0).iter().all(|l| !l.req.path.ends_with("/file")));
}

/// The server lists its files and then disappears: the sync ends soon and says why.
#[test]
fn a_webdav_server_that_disappears_is_not_asked_for_every_file() {
    struct Vanished<'a> {
        inner: &'a LocalHttp,
        asked: std::sync::atomic::AtomicUsize,
    }
    impl HttpBackend for Vanished<'_> {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            if req.method == "GET" && req.url.contains("/dav/") {
                self.asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Err(CoreError::Io("timed out".to_owned()));
            }
            self.inner.send(req)
        }
    }

    let env = Env::new("web-sync-webdav-vanished");
    env.fake.with(|st| {
        for n in 2..=9 {
            for file in ["prop", "zip"] {
                st.dav.insert(format!("/dav/zotero/ATTDOWN{n}.{file}"), Vec::new());
            }
            st.user.put_item(
                &format!("ATTDOWN{n}"),
                json!({
                    "itemType": "attachment",
                    "linkMode": "imported_file",
                    "contentType": "text/plain",
                    "filename": "remote.txt",
                    "md5": md5_bytes(b"remote"),
                }),
            );
        }
    });
    let local = LocalHttp::new(&env.fake.base);
    let http = Vanished { inner: &local, asked: Default::default() };
    let config = webdav_config(&env.fake, "secret");
    let summary = env
        .manager
        .sync_zotero_with_http(&env.db, Some(env.db_path.as_str()), &config, &http)
        .expect("items sync");
    assert_eq!(summary.pulled_items, 8, "{summary:?}");
    assert_eq!(http.asked.into_inner(), 3);
    // The first file is tried twice, the second once.
    assert_eq!(summary.files_failed, 2, "{summary:?}");
    let error = summary.webdav_error.expect("the problem is reported");
    assert!(error.contains("stopped answering"), "{error}");
}

// =================================================================================================
// Group libraries, synced by the app
// =================================================================================================

const LAB_FILE: &[u8] = b"shared lab protocol";

/// Two groups on the server: one that the person may edit, and one that is read-only for them.
fn with_groups(label: &str) -> Env {
    let env = Env::new(label);
    env.fake.with(|st| {
        st.add_group(LAB, "Lab", USER_ID, "members", "members");
        st.add_group(READ_ONLY, "Journal Club", 999, "admins", "admins");
        let lab = &mut st.groups.get_mut(&LAB).unwrap().lib;
        lab.put_collection("LABCOLL1", "Protocols");
        lab.put_item("LABPAPER", json!({"title": "Group paper", "collections": ["LABCOLL1"]}));
        lab.put_item(
            "LABFILE1",
            json!({
                "itemType": "attachment", "parentItem": "LABPAPER", "linkMode": "imported_file",
                "contentType": "text/plain", "filename": "protocol.txt", "title": "protocol.txt",
                "md5": md5_bytes(LAB_FILE)
            }),
        );
        lab.put_file("LABFILE1", LAB_FILE);
        let club = &mut st.groups.get_mut(&READ_ONLY).unwrap().lib;
        club.put_item("ROPAPER1", json!({"title": "Read-only paper"}));
        st.user.put_item("MYPAPER1", json!({"title": "My own paper"}));
    });
    env
}

fn library_of_group(env: &Env, group: i64) -> i64 {
    library_by_group_id(&env.db, group).unwrap().expect("the group is in Zinc").id
}

fn writes_to_groups(env: &Env) -> Vec<String> {
    let log = env.fake.log_since(0);
    let writes = log.iter().filter(|l| l.req.method != "GET" && l.req.path.starts_with("/groups/"));
    writes.map(|l| format!("{} {}", l.req.method, l.req.path)).collect()
}

#[test]
fn the_app_syncs_group_libraries_in_both_directions() {
    let env = with_groups("app-groups");
    let summary = env.sync();
    assert_eq!(summary.group_errors, Vec::<String>::new());
    assert_eq!(summary.files_downloaded, 1, "{summary:?}");
    let (lab, club) = (library_of_group(&env, LAB), library_of_group(&env, READ_ONLY));
    assert_eq!(item_library(&env.db, "LABPAPER"), Some(lab));
    assert_eq!(item_library(&env.db, "ROPAPER1"), Some(club));
    assert_eq!(item_library(&env.db, "MYPAPER1"), Some(1));
    assert_eq!(
        count(&env.db, &format!("SELECT count(*) AS n FROM collections WHERE key = 'LABCOLL1' AND library_id = {lab}")),
        1
    );
    let file = attachment_path(&env.db, "LABFILE1").expect("the file of the group has a path");
    assert_eq!(fs::read(file).unwrap(), LAB_FILE);
    assert_eq!(writes_to_groups(&env), Vec::<String>::new());

    // A change, a new item and a new file made here reach the group, and nothing else does.
    patch_title_at(&env.db, "LABPAPER", "Changed in Zinc", "2026-06-01T09:00:00Z");
    create_local_item(
        &env.db,
        "LABNEW01",
        lab,
        json!({"itemType": "journalArticle", "title": "Added in Zinc"}),
        "2026-06-01T09:00:00Z",
    );
    let folder = env.fixture.dir.join("storage").join("LABNEWF1");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("new.txt"), b"new file").unwrap();
    create_local_attachment(&env.db, "LABNEWF1", "LABNEW01", lab, "new.txt", &folder.join("new.txt"));
    // A change of the read-only group that is already in the queue is not sent.
    env.db
        .execute(
            &format!("INSERT INTO sync_outbox(type, key, op, library_id) VALUES('item', 'ROPAPER1', 'upsert', {club})"),
            &[],
        )
        .unwrap();
    let summary = env.sync();
    assert_eq!(summary.group_errors, Vec::<String>::new());
    assert_eq!(summary.files_uploaded, 1, "{summary:?}");
    env.fake.with(|st| {
        let lab = &st.groups[&LAB].lib;
        assert_eq!(lab.title("LABPAPER").as_deref(), Some("Changed in Zinc"));
        assert_eq!(lab.title("LABNEW01").as_deref(), Some("Added in Zinc"));
        assert!(lab.items.contains_key("LABNEWF1"));
        assert_eq!(st.user.items.keys().collect::<Vec<_>>(), ["MYPAPER1"]);
        assert_eq!(st.groups[&READ_ONLY].lib.version, 1);
    });
    assert!(writes_to_groups(&env).iter().all(|w| w.contains("/groups/100/")), "{:?}", writes_to_groups(&env));

    // A deletion by somebody else arrives too.
    env.fake.with(|st| st.groups.get_mut(&LAB).unwrap().lib.remove_item("LABNEW01"));
    env.sync();
    assert_eq!(item_library(&env.db, "LABNEW01"), None);
}

#[test]
fn a_file_that_nobody_has_uploaded_is_not_asked_for() {
    let env = with_groups("app-groups-no-file");
    env.fake.with(|st| {
        st.groups.get_mut(&LAB).unwrap().lib.put_item(
            "LABEMPTY",
            json!({
                "itemType": "attachment", "parentItem": "LABPAPER", "linkMode": "imported_file",
                "contentType": "application/pdf", "filename": "never.pdf", "title": "never.pdf"
            }),
        );
    });
    let summary = env.sync();
    assert_eq!((summary.files_downloaded, summary.files_failed), (1, 0), "{summary:?}");
    assert!(env.fake.log_since(0).iter().all(|l| !l.req.path.contains("LABEMPTY/file")));
}

#[test]
fn nothing_is_sent_to_groups_while_sending_is_off() {
    let env = with_groups("app-groups-receive-only");
    let config = ZoteroSyncConfig { push: false, ..sync_config() };
    env.sync_with(&config);
    patch_title_at(&env.db, "LABPAPER", "Changed in Zinc", "2026-06-01T09:00:00Z");
    let folder = env.fixture.dir.join("storage").join("LABNEWF1");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("new.txt"), b"new file").unwrap();
    let lab = library_of_group(&env, LAB);
    create_local_attachment(&env.db, "LABNEWF1", "LABPAPER", lab, "new.txt", &folder.join("new.txt"));
    let summary = env.sync_with(&config);
    assert_eq!((summary.pushed_items, summary.files_uploaded), (0, 0), "{summary:?}");
    assert_eq!(writes_to_groups(&env), Vec::<String>::new());
}

#[test]
fn files_of_groups_are_on_zotero_org_while_my_library_uses_webdav() {
    let env = with_groups("app-groups-webdav");
    let config = webdav_config(&env.fake, "secret");
    assert_eq!(env.sync_with(&config).files_downloaded, 1);
    let lab = library_of_group(&env, LAB);
    let folder = env.fixture.dir.join("storage").join("LABNEWF1");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("new.txt"), b"new file").unwrap();
    create_local_attachment(&env.db, "LABNEWF1", "LABPAPER", lab, "new.txt", &folder.join("new.txt"));
    let summary = env.sync_with(&config);
    assert_eq!((summary.files_uploaded, summary.files_failed), (1, 0), "{summary:?}");
    assert!(env.fake.with(|st| st.groups[&LAB].lib.files.contains_key("LABNEWF1")));
    assert!(env.fake.log_since(0).iter().all(|l| !l.req.path.contains("/dav/zotero/LAB")));
}

#[test]
fn keeping_both_versions_of_a_deleted_group_item_stays_in_the_group() {
    let env = with_groups("app-groups-deleted-conflict");
    assert!(env.sync().groups_changed);
    let lab = library_of_group(&env, LAB);
    env.db.execute("DELETE FROM items WHERE key IN ('LABFILE1', 'LABPAPER')", &[]).unwrap();
    env.fake.with(|st| {
        st.groups.get_mut(&LAB).unwrap().lib.put_item(
            "LABPAPER",
            json!({"title": "Changed there", "dateModified": "2020-01-01T00:00:00Z"}),
        );
    });
    let summary = env.sync();
    let [conflict] = &summary.conflicts[..] else { panic!("one conflict: {summary:?}") };
    assert_eq!((conflict.library_id, item_library(&env.db, "LABPAPER")), (Some(lab), None));
    let outcome = resolve_conflict(&env.db, conflict, ConflictResolution::KeepBoth, None).unwrap();
    assert_eq!(item_library(&env.db, &outcome.created_copy_key.unwrap()), Some(lab));
}

#[test]
fn leaving_a_group_counts_as_a_change() {
    let env = with_groups("app-groups-left");
    env.sync();
    let summary = env.sync();
    assert!(!summary.changed_library(), "{summary:?}");
    env.fake.with(|st| st.groups.remove(&READ_ONLY));
    let summary = env.sync();
    assert!(summary.groups_changed && summary.changed_library(), "{summary:?}");
    assert!(library_by_group_id(&env.db, READ_ONLY).unwrap().unwrap().removed);
}

/// Somebody keeps saving into a group while Zinc reads it, for example a large import.
struct Busy<'a>(&'a Env, i64);

impl HttpBackend for Busy<'_> {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        if req.method == "GET" && req.url.contains(&format!("/groups/{}/", self.1)) {
            self.0.fake.with(|st| st.groups.get_mut(&self.1).unwrap().lib.version += 1);
        }
        self.0.http.send(req)
    }
}

/// "Journal Club" comes before "Lab" by name.
#[test]
fn a_busy_group_does_not_stop_the_others() {
    let env = with_groups("app-groups-busy");
    let http = Busy(&env, READ_ONLY);
    let summary = env.manager.sync_zotero_with_http(&env.db, Some(&env.db_path), &sync_config(), &http).unwrap();
    assert!(summary.group_errors[0].starts_with("Journal Club: "), "{summary:?}");
    assert!(item_library(&env.db, "LABPAPER").is_some(), "the other group is synced: {}", summary.message);
}

/// Fails the first statement that contains the text, as a library that is locked for too long does.
struct LockedOnce<'a>(&'a RusqliteBackend, &'static str, AtomicBool);

impl LockedOnce<'_> {
    fn check(&self, sql: &str) -> CoreResult<()> {
        if sql.contains(self.1) && !self.2.swap(true, Ordering::SeqCst) {
            return Err(CoreError::Sql("database is locked".to_owned()));
        }
        Ok(())
    }
}

impl SqlBackend for LockedOnce<'_> {
    fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<zn_base::traits::SqlRow>> {
        self.check(sql).and_then(|()| self.0.query_rows(sql, params))
    }
    fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
        self.check(sql).and_then(|()| self.0.execute(sql, params))
    }
    fn execute_batch(&self, sql: &str) -> CoreResult<()> {
        self.check(sql).and_then(|()| self.0.execute_batch(sql))
    }
    fn last_insert_rowid(&self) -> CoreResult<i64> {
        self.0.last_insert_rowid()
    }
}

/// The library is locked while the rights of the key are saved.
#[test]
fn new_rights_of_the_key_arrive_also_after_a_failed_sync() {
    let env = with_groups("app-groups-key-rights");
    env.fake.with(|st| st.can_write = false);
    env.sync();
    let editable = || library_by_group_id(&env.db, LAB).unwrap().unwrap().editable;
    assert!(!editable());
    env.fake.with(|st| st.can_write = true);
    let db = LockedOnce(&env.db, "SET group_version = 0", AtomicBool::new(false));
    env.manager.sync_zotero_with_http(&db, Some(&env.db_path), &sync_config(), &env.http).unwrap_err();
    for _ in 0..3 {
        env.sync();
    }
    assert!(editable(), "the key may write to the group now");
}

/// Proven for a model in `docs/spikes/verus-zn-sync/groups.rs` (C2 to C5).
#[test]
fn a_change_waits_until_the_person_may_edit_the_group_again() {
    type Change = fn(&mut State);
    let lose_the_right: Change = |st| {
        let lab = st.groups.get_mut(&LAB).unwrap();
        (lab.owner, lab.library_editing, lab.record_version) = (999, "admins".to_owned(), 2);
    };
    let get_it_back: Change = |st| {
        let lab = st.groups.get_mut(&LAB).unwrap();
        (lab.owner, lab.record_version) = (USER_ID, 3);
    };
    // While the person is out of the group, the server does not list it.
    let leave: Change = |st| {
        let lab = st.groups.remove(&LAB).unwrap();
        st.groups.insert(-LAB, lab);
    };
    let join_again: Change = |st| {
        let lab = st.groups.remove(&-LAB).unwrap();
        st.groups.insert(LAB, lab);
    };
    for (name, away, back) in [("rights", lose_the_right, get_it_back), ("member", leave, join_again)] {
        let env = with_groups(&format!("app-groups-{name}"));
        env.sync();
        patch_title_at(&env.db, "LABPAPER", "Changed in Zinc", "2026-06-01T09:00:00Z");
        env.fake.with(away);
        for _ in 0..2 {
            assert_eq!(env.sync().pushed_items, 0, "{name}");
        }
        assert_eq!(writes_to_groups(&env), Vec::<String>::new(), "{name}");

        // Others go on meanwhile, and the group comes back with both.
        env.fake.with(|st| {
            let id = if st.groups.contains_key(&LAB) { LAB } else { -LAB };
            let lab = &mut st.groups.get_mut(&id).unwrap().lib;
            lab.put_item("LABNEW01", json!({"title": "Added by others"}));
            lab.remove_item("LABFILE1");
        });
        env.fake.with(back);
        let summary = env.sync();
        assert_eq!((summary.pushed_items, &summary.group_errors), (1, &vec![]), "{name}: {summary:?}");
        let sent = env.fake.with(|st| st.groups[&LAB].lib.title("LABPAPER"));
        assert_eq!(sent.as_deref(), Some("Changed in Zinc"), "{name}");
        assert_eq!(title_of(&env.db, "LABNEW01").as_deref(), Some("Added by others"), "{name}");
        assert_eq!(item_library(&env.db, "LABFILE1"), None, "{name}");
    }
}

/// zotero.org reports every new version, also of Zinc's own changes. Only one that Zinc does not know
/// starts a sync, so these must come to an end (C2 in `docs/spikes/verus-zn-sync/triggers.rs`).
#[test]
fn after_an_upload_one_more_sync_knows_every_version() {
    let env = with_groups("app-groups-own-versions");
    env.sync();
    let lab = library_of_group(&env, LAB);
    let versions = || {
        let known = zn_sync::websync::library::web_versions(&env.db, lab).unwrap();
        (known.pull.max(known.write), env.fake.with(|st| st.groups[&LAB].lib.version))
    };
    patch_title_at(&env.db, "LABPAPER", "Changed in Zinc", "2026-06-01T09:00:00Z");
    let before = versions();
    env.sync();
    let sent = versions();
    assert!(sent.0 == sent.1 && sent.1 > before.1, "its own change is no news: {sent:?}");

    let folder = env.fixture.dir.join("storage").join("LABNEWF1");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("new.txt"), b"new file").unwrap();
    create_local_attachment(&env.db, "LABNEWF1", "LABPAPER", lab, "new.txt", &folder.join("new.txt"));
    assert_eq!(env.sync().files_uploaded, 1);
    let uploaded = versions();
    assert!(uploaded.0 < uploaded.1, "somebody else's change could be in it: {uploaded:?}");
    env.sync();
    assert_eq!(versions(), (uploaded.1, uploaded.1), "the next sync reads it and changes nothing");
}

#[test]
fn a_group_that_fails_does_not_stop_the_others() {
    let env = with_groups("app-groups-error");
    env.fake.with(|st| {
        st.inject_api_replies.push(("/groups/200/".to_owned(), Reply::text(403, "Forbidden")));
    });
    let summary = env.sync();
    assert_eq!(summary.group_errors.len(), 1, "{summary:?}");
    assert!(summary.group_errors[0].starts_with("Journal Club: "), "{summary:?}");
    assert!(!summary.group_errors[0].contains("Web API"), "{summary:?}");
    assert!(summary.message.contains("Journal Club"), "{summary:?}");
    assert_eq!(item_library(&env.db, "LABPAPER"), Some(library_of_group(&env, LAB)));
    assert_eq!(item_library(&env.db, "MYPAPER1"), Some(1));
    assert_eq!(item_library(&env.db, "ROPAPER1"), None);

    let summary = env.sync();
    assert_eq!(summary.group_errors, Vec::<String>::new());
    assert!(item_library(&env.db, "ROPAPER1").is_some());
}

#[test]
fn a_group_file_conflict_stays_in_the_group_and_is_reported_once() {
    let env = with_groups("app-groups-file-conflict");
    env.sync();
    let lab = library_of_group(&env, LAB);
    let file = attachment_path(&env.db, "LABFILE1").expect("group file downloaded");
    fs::write(&file, b"local protocol edit").unwrap();
    env.fake.with(|st| {
        let g = &mut st.groups.get_mut(&LAB).unwrap().lib;
        let remote = b"remote protocol edit";
        g.put_file("LABFILE1", remote);
        g.put_item(
            "LABFILE1",
            json!({
                "itemType": "attachment", "parentItem": "LABPAPER", "linkMode": "imported_file",
                "contentType": "text/plain", "filename": "protocol.txt", "title": "protocol.txt",
                "md5": md5_bytes(remote)
            }),
        );
    });
    let summary = env.sync();
    let [conflict] = &summary.conflicts[..] else {
        panic!("expected exactly one conflict: {:?}", summary.conflicts);
    };
    assert_eq!((conflict.item_key.as_str(), conflict.library_id), ("LABFILE1", Some(lab)));
    let outcome = resolve_conflict(&env.db, conflict, ConflictResolution::KeepBoth, None).unwrap();
    assert_eq!(item_library(&env.db, &outcome.created_copy_key.unwrap()), Some(lab));
}

#[test]
fn group_list_is_not_refetched_when_key_access_is_unchanged() {
    let env = with_groups("app-groups-no-refetch");
    let full_group_fetches = || {
        env.fake
            .log_since(0)
            .into_iter()
            .filter(|l| l.req.path == format!("/users/{USER_ID}/groups") && !l.req.query.contains_key("format"))
            .count()
    };
    env.sync();
    assert_eq!(full_group_fetches(), 1);
    env.sync();
    assert_eq!(full_group_fetches(), 1, "same key access should not refetch full group list");

    env.fake.with(|st| st.can_write = false);
    env.sync();
    assert_eq!(full_group_fetches(), 2, "changed group access should refetch group list");
}

// =================================================================================================
// Group libraries (through the engine below ServicesManager)
// =================================================================================================

#[test]
fn group_libraries_sync_files_and_read_only_groups_never_receive_writes() {
    let fixture = TempLibraryFixture::empty("web-sync-groups").expect("create temp library");
    let db = fixture.open_db().expect("open temp library");
    let fake = FakeZotero::start();
    let http = LocalHttp::new(&fake.base);
    let lab_file = b"shared lab protocol".to_vec();
    fake.with(|st| {
        // The user owns the lab group (full edit rights). The other group is owned by someone
        // else and only admins may edit it: the user is a read-only member.
        st.add_group(LAB, "Lab Group", USER_ID, "members", "members");
        st.add_group(READ_ONLY, "Read Only Group", 999, "admins", "admins");
        let lab = &mut st.groups.get_mut(&LAB).expect("lab group").lib;
        lab.put_item(
            "LABPAPER",
            json!({"title": "Group paper", "dateModified": "2026-01-10T08:00:00Z"}),
        );
        lab.put_item(
            "LABFILE1",
            json!({
                "itemType": "attachment",
                "parentItem": "LABPAPER",
                "linkMode": "imported_file",
                "contentType": "text/plain",
                "filename": "protocol.txt",
                "title": "protocol.txt",
                "md5": md5_bytes(&lab_file),
                "dateModified": "2026-01-10T08:00:01Z"
            }),
        );
        lab.put_file("LABFILE1", &lab_file);
        let read_only = &mut st.groups.get_mut(&READ_ONLY).expect("read-only group").lib;
        read_only.put_item(
            "ROPAPER1",
            json!({"title": "Read-only group paper", "dateModified": "2026-01-10T08:00:00Z"}),
        );
    });

    let base = fake.base.clone();
    let svc = WebSyncService::new(
        &db,
        WebSyncOptions {
            key_store: Some(Arc::new(MemoryKeyStore::new(None))),
            api_base: Some(Arc::new(move || base.clone())),
            data_dir: Some(fixture.dir.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    svc.set_key(&db, &http, API_KEY)
        .expect("the key is accepted");
    svc.set_options(&db, Some(true), Some(FilesMode::Sync))
        .expect("turn on pushing and file sync");

    // --- First sync: both groups are discovered and pulled -------------------------------------
    let first = svc.sync_now(&db, &NativeFs, &http).expect("first sync");
    assert_eq!(first.last_error, None, "{first:?}");
    assert_eq!(first.groups.len(), 2, "{first:?}");
    let lab_status = first
        .groups
        .iter()
        .find(|g| g.group_id == LAB)
        .expect("lab group listed");
    let ro_status = first
        .groups
        .iter()
        .find(|g| g.group_id == READ_ONLY)
        .expect("read-only group listed");
    assert_eq!(lab_status.name, "Lab Group");
    assert!(
        lab_status.editable && lab_status.files_editable,
        "{lab_status:?}"
    );
    assert!(
        !ro_status.editable && !ro_status.files_editable,
        "{ro_status:?}"
    );
    assert_eq!(lab_status.last_error, None);
    assert_eq!(ro_status.last_error, None);

    let lab_lib = library_by_group_id(&db, LAB)
        .expect("look up the lab library")
        .expect("lab library exists");
    let ro_lib = library_by_group_id(&db, READ_ONLY)
        .expect("look up the read-only library")
        .expect("read-only library exists");
    assert!(lab_lib.editable && lab_lib.files_editable);
    assert!(!ro_lib.editable && !ro_lib.files_editable);
    assert_eq!(item_library(&db, "LABPAPER"), Some(lab_lib.id));
    assert_eq!(item_library(&db, "ROPAPER1"), Some(ro_lib.id));

    // The group's file was downloaded with the group's own file endpoint.
    assert_eq!(
        first.file_job.as_ref().map(|job| (job.done, job.failed)),
        Some((1, 0)),
        "{first:?}"
    );
    let downloaded = attachment_path(&db, "LABFILE1").expect("the group file has a path");
    assert_eq!(
        fs::read(&downloaded).expect("read downloaded group file"),
        lab_file
    );
    assert!(
        fake.log_since(0)
            .iter()
            .any(|l| l.req.path == "/groups/100/items/LABFILE1/file"),
        "downloaded via /groups/<id>/items/<key>/file"
    );

    // --- Read-only group: the app refuses writes locally ---------------------------------------
    let refused_create = create_item(
        &db,
        &obj(json!({"itemType": "journalArticle", "title": "Not allowed"})),
        Some(ro_lib.id),
        CreateItemOptions::default(),
    )
    .err()
    .expect("a read-only group refuses new items");
    assert!(
        matches!(refused_create, CoreError::Http { status: 403, .. }),
        "{refused_create}"
    );
    let refused_edit = patch_item(&db, "ROPAPER1", &obj(json!({"title": "Changed"})))
        .err()
        .expect("a read-only group refuses edits");
    assert!(
        matches!(refused_edit, CoreError::Http { status: 403, .. }),
        "{refused_edit}"
    );
    assert_eq!(
        title_of(&db, "ROPAPER1").as_deref(),
        Some("Read-only group paper")
    );

    // A change that predates the group becoming read-only is still sitting in the outbox.
    db.execute(
        "UPDATE libraries SET editable = 1 WHERE group_id = ?",
        &[SqlValue::Integer(READ_ONLY)],
    )
    .expect("temporarily allow edits");
    create_local_item(
        &db,
        "ROSTALE1",
        ro_lib.id,
        json!({"itemType": "journalArticle", "title": "Edited before the group became read-only"}),
        "2026-05-01T08:00:00Z",
    );
    db.execute(
        "UPDATE libraries SET editable = 0 WHERE group_id = ?",
        &[SqlValue::Integer(READ_ONLY)],
    )
    .expect("make the group read-only again");

    // --- Writable group: a new item and a new file ---------------------------------------------
    let folder = fixture.dir.join("storage").join("LABATT01");
    fs::create_dir_all(&folder).expect("create the group attachment folder");
    let file_path = folder.join("lab-notes.txt");
    let notes = b"notes written in the lab".to_vec();
    fs::write(&file_path, &notes).expect("write the group file");
    create_local_item(
        &db,
        "LABNEW01",
        lab_lib.id,
        json!({"itemType": "journalArticle", "title": "Authored in the lab group"}),
        "2026-05-01T09:00:00Z",
    );
    create_local_attachment(
        &db,
        "LABATT01",
        "LABNEW01",
        lab_lib.id,
        "lab-notes.txt",
        &file_path,
    );
    let lab_version_before = fake.with(|st| st.groups[&LAB].lib.version);
    let mark = fake.log_len();

    let second = svc.sync_now(&db, &NativeFs, &http).expect("second sync");

    // The writable group received the item and the file, guarded by the group's own version.
    fake.with(|st| {
        let lab = &st.groups[&LAB].lib;
        assert_eq!(
            lab.title("LABNEW01").as_deref(),
            Some("Authored in the lab group")
        );
        assert!(lab.items.contains_key("LABATT01"));
        assert_eq!(
            lab.files.get("LABATT01"),
            Some(&notes),
            "the group file was uploaded"
        );
        assert_eq!(st.upload_auths.len(), 1);
        assert_eq!(st.upload_auths[0].group, Some(LAB));
        assert_eq!(st.upload_auths[0].if_none_match.as_deref(), Some("*"));
        assert!(st.key_leaks.is_empty());
    });
    let log = fake.log_since(mark);
    let lab_posts = metadata_writes(&log, "/groups/100/items");
    assert_eq!(lab_posts.len(), 1);
    assert_eq!(
        header(&lab_posts[0], "if-unmodified-since-version"),
        Some(lab_version_before.to_string())
    );
    let lab_status = second
        .groups
        .iter()
        .find(|g| g.group_id == LAB)
        .expect("lab group listed");
    assert_eq!(
        lab_status.pending, 0,
        "everything in the lab group was pushed"
    );

    // The read-only group never received a write of any kind, and its local change was not lost.
    let all = fake.log_since(0);
    assert!(
        all.iter()
            .filter(|l| l.req.path.starts_with("/groups/200"))
            .all(|l| l.req.method == "GET"),
        "no write was sent to the read-only group"
    );
    fake.with(|st| {
        let ro = &st.groups[&READ_ONLY].lib;
        assert_eq!(
            ro.items.len(),
            1,
            "the read-only group is unchanged on the server"
        );
        assert!(ro.files.is_empty());
    });
    let ro_status = second
        .groups
        .iter()
        .find(|g| g.group_id == READ_ONLY)
        .expect("read-only group listed");
    assert!(!ro_status.editable);
    assert_eq!(
        ro_status.pending, 1,
        "the unsent local change is kept, not dropped"
    );
}

// =================================================================================================
// Live HTTP protocol edge cases: per-object 412, Retry-After / Backoff, annotations, snapshot ZIPs
// =================================================================================================

#[test]
fn batch_write_per_object_412_commits_clean_item_and_repulls_conflicted_item() {
    let fixture = TempLibraryFixture::empty("web-sync-batch-412").expect("create temp library");
    let db = fixture.open_db().expect("open temp library");
    let fake = FakeZotero::start();
    let http = LocalHttp::new(&fake.base);
    fake.with(|st| {
        st.user.put_item(
            "BATCHOK1",
            json!({"title": "Clean original", "dateModified": "2026-01-10T08:00:00Z"}),
        );
        st.user.put_item(
            "BATCHCF1",
            json!({"title": "Conflicted original", "dateModified": "2026-01-10T08:00:01Z"}),
        );
    });

    let base = fake.base.clone();
    let svc = WebSyncService::new(
        &db,
        WebSyncOptions {
            key_store: Some(Arc::new(MemoryKeyStore::new(None))),
            api_base: Some(Arc::new(move || base.clone())),
            data_dir: Some(fixture.dir.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    svc.set_key(&db, &http, API_KEY)
        .expect("the key is accepted");
    svc.set_options(&db, Some(true), Some(FilesMode::Off))
        .expect("enable pushing");

    let first = svc.sync_now(&db, &NativeFs, &http).expect("initial sync");
    assert_eq!(first.last_error, None, "{first:?}");
    assert_eq!(title_of(&db, "BATCHOK1").as_deref(), Some("Clean original"));
    assert_eq!(
        title_of(&db, "BATCHCF1").as_deref(),
        Some("Conflicted original")
    );

    // Edit both items locally so both go out in one batched POST.
    patch_title_at(&db, "BATCHOK1", "Clean local edit", "2026-06-01T10:00:00Z");
    patch_title_at(
        &db,
        "BATCHCF1",
        "Conflicting local edit",
        "2026-06-01T10:00:00Z",
    );

    // Advance only BATCHCF1's per-object version on the server while keeping the library header
    // version unchanged so the batch POST returns HTTP 200 with a per-object `failed: 412`.
    fake.before_next_write(|st| {
        if let Some((ver, data)) = st.user.items.get_mut("BATCHCF1") {
            *ver = 3;
            data.insert("version".to_owned(), json!(3));
            data.insert("title".to_owned(), json!("Concurrent remote edit"));
            data.insert("dateModified".to_owned(), json!("2026-06-01T12:00:00Z"));
        }
    });

    let mark = fake.log_len();
    let second = svc.sync_now(&db, &NativeFs, &http).expect("second sync");
    assert!(
        second
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("BATCHCF1")),
        "per-object 412 failure should be surfaced in last_error: {second:?}"
    );

    // The clean item was committed in the batch POST; the conflicted item triggered a re-pull
    // and resolved to the newer remote version while recording a conflict entry.
    fake.with(|st| {
        assert_eq!(
            st.user.title("BATCHOK1").as_deref(),
            Some("Clean local edit")
        );
        assert_eq!(
            st.user.title("BATCHCF1").as_deref(),
            Some("Concurrent remote edit")
        );
    });
    assert_eq!(
        title_of(&db, "BATCHOK1").as_deref(),
        Some("Clean local edit")
    );
    assert_eq!(
        title_of(&db, "BATCHCF1").as_deref(),
        Some("Concurrent remote edit")
    );
    assert_eq!(local_item_version(&db, "BATCHOK1"), Some(3));
    assert_eq!(local_item_version(&db, "BATCHCF1"), Some(3));
    assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_outbox"), 0);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM sync_conflicts WHERE key = 'BATCHCF1'"
        ),
        1,
        "per-object 412 conflict must be recorded for BATCHCF1"
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM sync_conflicts WHERE key = 'BATCHOK1'"
        ),
        0,
        "BATCHOK1 succeeded cleanly and must not have a conflict"
    );

    // Wire proof: batch POST returned 200 (not library-level 412) and was followed by a re-pull.
    let log = fake.log_since(mark);
    let post_idx = log
        .iter()
        .position(|l| l.req.method == "POST" && l.req.path == "/users/42/items")
        .expect("batch POST recorded");
    assert_eq!(log[post_idx].status, 200);
    assert!(
        log[post_idx + 1..]
            .iter()
            .any(|l| l.req.method == "GET" && l.req.path == "/users/42/items"),
        "a per-object 412 must trigger a follow-up GET pull"
    );
}

#[test]
fn retry_after_and_backoff_headers_pace_and_retry_over_live_http() {
    let fixture = TempLibraryFixture::empty("web-sync-backoff").expect("create temp library");
    let db = fixture.open_db().expect("open temp library");
    let fake = FakeZotero::start();
    let http = LocalHttp::new(&fake.base);
    fake.with(|st| {
        st.user.put_item(
            "PACED001",
            json!({"title": "Paced paper", "dateModified": "2026-01-10T08:00:00Z"}),
        );
    });

    // Inject a 429 + Retry-After on the first /items call, then a Backoff header on the retried
    // 200 /items response so the following request pauses before hitting the wire.
    fake.inject_next_reply(
        "/users/42/items",
        Reply::text(429, "Too Many Requests").with_header("Retry-After", "7"),
    );
    fake.inject_next_header("/users/42/items", "Backoff", "3");

    let now_ms = Arc::new(AtomicI64::new(1_000_000));
    let sleeps = Arc::new(Mutex::new(Vec::<u64>::new()));
    let now_for_client = Arc::clone(&now_ms);
    let now_for_sleep = Arc::clone(&now_ms);
    let sleeps_for_client = Arc::clone(&sleeps);

    let base = fake.base.clone();
    let svc = WebSyncService::new(
        &db,
        WebSyncOptions {
            key_store: Some(Arc::new(MemoryKeyStore::new(None))),
            api_base: Some(Arc::new(move || base.clone())),
            sleep: Some(Arc::new(move |ms| {
                sleeps_for_client
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(ms);
                now_for_sleep.fetch_add(ms as i64, Ordering::SeqCst);
            })),
            now: Some(Arc::new(move || now_for_client.load(Ordering::SeqCst))),
            data_dir: Some(fixture.dir.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    svc.set_key(&db, &http, API_KEY)
        .expect("the key is accepted");
    svc.set_options(&db, Some(false), Some(FilesMode::Off))
        .expect("configure pull-only sync");

    let status = svc.sync_now(&db, &NativeFs, &http).expect("paced sync");
    assert_eq!(status.last_error, None, "{status:?}");
    assert_eq!(title_of(&db, "PACED001").as_deref(), Some("Paced paper"));

    let recorded = sleeps.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        recorded.contains(&7_000),
        "expected Retry-After: 7 pause (7000 ms), got {recorded:?}"
    );
    assert!(
        recorded.contains(&3_000),
        "expected Backoff: 3 pause (3000 ms), got {recorded:?}"
    );

    let log = fake.log_since(0);
    let item_statuses: Vec<u16> = log
        .iter()
        .filter(|l| l.req.method == "GET" && l.req.path == "/users/42/items")
        .map(|l| l.status)
        .collect();
    assert!(
        item_statuses.first() == Some(&429) && item_statuses.contains(&200),
        "expected 429 followed by retried 200 on /users/42/items; got {item_statuses:?}"
    );
}

#[test]
fn annotations_pull_push_and_delete_over_live_http() {
    let fixture = TempLibraryFixture::empty("web-sync-annotations").expect("create temp library");
    let db = fixture.open_db().expect("open temp library");
    let fake = FakeZotero::start();
    let http = LocalHttp::new(&fake.base);
    fake.with(|st| {
        st.user.put_item(
            "ANNPAP01",
            json!({"title": "Annotated paper", "dateModified": "2026-01-10T08:00:00Z"}),
        );
        st.user.put_item(
            "ANNATT01",
            json!({
                "itemType": "attachment",
                "parentItem": "ANNPAP01",
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "filename": "paper.pdf",
                "title": "paper.pdf",
                "dateModified": "2026-01-10T08:00:01Z"
            }),
        );
        st.user.put_item(
            "ANNREM01",
            json!({
                "itemType": "annotation",
                "parentItem": "ANNATT01",
                "annotationType": "highlight",
                "annotationColor": "#ffd400",
                "annotationSortIndex": "00001|000000|00000",
                "annotationPosition": "{\"pageIndex\":0,\"rects\":[[10,20,100,40]]}",
                "annotationText": "Remote highlighted sentence",
                "annotationComment": "Remote note",
                "annotationPageLabel": "1",
                "dateModified": "2026-01-10T08:00:02Z"
            }),
        );
    });

    let base = fake.base.clone();
    let svc = WebSyncService::new(
        &db,
        WebSyncOptions {
            key_store: Some(Arc::new(MemoryKeyStore::new(None))),
            api_base: Some(Arc::new(move || base.clone())),
            data_dir: Some(fixture.dir.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    svc.set_key(&db, &http, API_KEY)
        .expect("the key is accepted");
    svc.set_options(&db, Some(true), Some(FilesMode::Off))
        .expect("enable pushing");

    // 1. Pull remote annotation into local `annotations` table.
    let first = svc.sync_now(&db, &NativeFs, &http).expect("initial sync");
    assert_eq!(first.last_error, None, "{first:?}");
    let local_anns = get_annotations(&db, "ANNATT01").expect("read local annotations");
    assert_eq!(local_anns.len(), 1, "{local_anns:?}");
    assert_eq!(local_anns[0]["id"], "ANNREM01");
    assert_eq!(local_anns[0]["type"], "highlight");
    assert_eq!(local_anns[0]["color"], "#ffd400");
    assert_eq!(local_anns[0]["text"], "Remote highlighted sentence");
    assert_eq!(local_anns[0]["comment"], "Remote note");
    assert_eq!(local_anns[0]["position"]["pageIndex"], 0);

    // 2. Create a local annotation and push it to FakeZotero as a Web API v3 annotation item.
    upsert_annotations_at(
        &db,
        "ANNATT01",
        &[json!({
            "id": "ANNLOC01",
            "type": "highlight",
            "color": "#5fb236",
            "sortIndex": "00002|000000|00000",
            "position": { "pageIndex": 1, "rects": [[15, 25, 120, 45]] },
            "text": "Local highlight",
            "comment": "Added locally",
            "pageLabel": "2"
        })],
        Some("2026-02-01T10:00:00Z"),
    )
    .expect("upsert local annotation");

    let second = svc.sync_now(&db, &NativeFs, &http).expect("push sync");
    assert_eq!(second.last_error, None, "{second:?}");
    assert_eq!(count(&db, "SELECT count(*) AS n FROM sync_outbox"), 0);
    fake.with(|st| {
        let (_, remote) = st
            .user
            .items
            .get("ANNLOC01")
            .expect("local annotation pushed to server");
        assert_eq!(
            remote.get("itemType").and_then(Value::as_str),
            Some("annotation")
        );
        assert_eq!(
            remote.get("parentItem").and_then(Value::as_str),
            Some("ANNATT01")
        );
        assert_eq!(
            remote.get("annotationText").and_then(Value::as_str),
            Some("Local highlight")
        );
        assert_eq!(
            remote.get("annotationComment").and_then(Value::as_str),
            Some("Added locally")
        );
        assert_eq!(
            remote.get("annotationColor").and_then(Value::as_str),
            Some("#5fb236")
        );
        let pos_str = remote
            .get("annotationPosition")
            .and_then(Value::as_str)
            .expect("annotationPosition serialized as JSON string");
        let pos: Value = serde_json::from_str(pos_str).expect("valid position JSON");
        assert_eq!(pos["pageIndex"], 1);
    });

    // 3. Delete the remote annotation locally and push the deletion over live HTTP.
    delete_annotations(&db, "ANNATT01", &["ANNREM01".to_owned()])
        .expect("delete local annotation");
    let third = svc.sync_now(&db, &NativeFs, &http).expect("delete sync");
    assert_eq!(third.last_error, None, "{third:?}");
    fake.with(|st| {
        assert!(
            !st.user.items.contains_key("ANNREM01"),
            "deleted annotation removed on server"
        );
        assert!(
            st.user
                .deleted_items
                .iter()
                .any(|(k, _)| k == "ANNREM01"),
            "annotation deletion recorded on server"
        );
    });
}

#[test]
fn snapshot_zip_downloads_extracts_assets_and_filters_unsafe_entries_over_live_http() {
    let fixture = TempLibraryFixture::empty("web-sync-snapshot-zip").expect("create temp library");
    let db = fixture.open_db().expect("open temp library");
    let fake = FakeZotero::start();
    let http = LocalHttp::new(&fake.base);

    let html_body = b"<html><head><title>Saved</title></head><body>Hello snapshot</body></html>";
    let css_body = b"body { color: #111; }";
    let zip_bytes = write_zip(&[
        ZipWriteEntry {
            name: "index.html",
            data: html_body,
            deflate: true,
        },
        ZipWriteEntry {
            name: "assets/style.css",
            data: css_body,
            deflate: true,
        },
        ZipWriteEntry {
            name: "../escape.txt",
            data: b"must not escape storage dir",
            deflate: false,
        },
        ZipWriteEntry {
            name: ".zotero-ft-info",
            data: b"internal metadata",
            deflate: false,
        },
    ])
    .expect("build snapshot zip");

    fake.with(|st| {
        st.user.put_item(
            "SNAPPAP1",
            json!({
                "itemType": "webpage",
                "title": "Snapshot Article",
                "url": "https://example.org/article",
                "dateModified": "2026-01-10T08:00:00Z"
            }),
        );
        st.user.put_item(
            "SNAPATT1",
            json!({
                "itemType": "attachment",
                "parentItem": "SNAPPAP1",
                "linkMode": "imported_url",
                "contentType": "text/html",
                "filename": "index.html",
                "title": "Snapshot",
                "md5": md5_bytes(&zip_bytes),
                "dateModified": "2026-01-10T08:00:01Z"
            }),
        );
        st.user.put_file("SNAPATT1", &zip_bytes);
    });

    let base = fake.base.clone();
    let svc = WebSyncService::new(
        &db,
        WebSyncOptions {
            key_store: Some(Arc::new(MemoryKeyStore::new(None))),
            api_base: Some(Arc::new(move || base.clone())),
            data_dir: Some(fixture.dir.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    svc.set_key(&db, &http, API_KEY)
        .expect("the key is accepted");
    svc.set_options(&db, Some(false), Some(FilesMode::Sync))
        .expect("enable file sync");

    let status = svc.sync_now(&db, &NativeFs, &http).expect("snapshot sync");
    assert_eq!(status.last_error, None, "{status:?}");
    assert_eq!(
        status.file_job.as_ref().map(|job| (job.done, job.failed)),
        Some((1, 0)),
        "{status:?}"
    );

    let main_path = attachment_path(&db, "SNAPATT1").expect("snapshot path recorded");
    assert!(
        main_path.ends_with("index.html"),
        "main file should be index.html, got {main_path}"
    );
    assert_eq!(fs::read(&main_path).expect("read extracted html"), html_body);

    let snap_dir = fixture.dir.join("storage").join("SNAPATT1");
    assert_eq!(
        fs::read(snap_dir.join("assets").join("style.css")).expect("read extracted asset"),
        css_body
    );
    assert!(
        !snap_dir.join(".zotero-ft-info").exists(),
        ".zotero-* internal files must be filtered out"
    );
    assert!(
        !fixture.dir.join("storage").join("escape.txt").exists(),
        "path traversal entries must never escape storage/<key>/"
    );
    fake.with(|st| {
        assert!(
            st.key_leaks.is_empty(),
            "redirected snapshot download must never send API key to blob host: {:?}",
            st.key_leaks
        );
    });
}
