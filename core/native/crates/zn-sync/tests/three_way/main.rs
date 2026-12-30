//! Zinc, Zotero on the same computer and zotero.org change at the same time, in random order.
//!
//! Zinc's side is the real code. zotero.org and Zotero, with its own sync, are models that follow
//! their published behaviour. Whatever the order, all three must end up the same, stop talking, and
//! keep every edit that nobody else contradicted.
#![cfg(not(target_arch = "wasm32"))]

mod faults;
mod groups;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::files::storage::NativeFs;
use zn_sync::sync::api::{SyncOptions, SyncService};
use zn_sync::sync::protocol::{
    BASELINE_CHANGED, EntityType, WriteOp, ZoteroApplyOutput, ZoteroChanges, ZoteroDelete, ZoteroReader,
    ZoteroUpsert, ZoteroWrite, ZoteroWriteResult, ZoteroWriter,
};
use zn_sync::websync::client::{ClientOptions, ZoteroWebClient, is_precondition_failed};
use zn_sync::websync::merge::{MergeKind, Side, patch, reconcile, same_version};
use zn_sync::websync::pull::{PullContext, pull_once};
use zn_sync::websync::push::{PushContext, push_once};
use zn_sync::websync::state::{SyncModeName, set_state, set_sync_mode};
use zn_sync::zotero_db::reader::KnownKeys;

type Object = Map<String, Value>;
const USER: i64 = 7;

fn at(tick: i64) -> String {
    let (h, m, s) = (tick / 3600, tick / 60 % 60, tick % 60);
    format!("2026-06-{:02}T{:02}:{m:02}:{s:02}Z", 1 + h / 24, h % 24)
}

fn object(value: Value) -> Object {
    value.as_object().unwrap().clone()
}

fn is_collection(data: &Object) -> bool {
    data.contains_key("name")
}

fn text<'a>(data: &'a Object, field: &str) -> &'a str {
    data.get(field).and_then(Value::as_str).unwrap_or("")
}

fn change_list(data: &mut Object, field: &str, value: Value, add: bool) {
    let mut list = data.get(field).and_then(Value::as_array).cloned().unwrap_or_default();
    // A tag can carry its type or not.
    list.retain(|v| *v != value && (value.get("tag").is_none() || v.get("tag") != value.get("tag")));
    if add {
        list.push(value);
    }
    data.insert(field.to_owned(), Value::Array(list));
}

fn is_in(data: &Object, key: &str) -> bool {
    text(data, "parentItem") == key || text(data, "parentCollection") == key
}

/// zotero.org.
#[derive(Clone, Default)]
struct Server {
    version: i64,
    objects: BTreeMap<String, (i64, Object)>,
    deleted: BTreeMap<String, (i64, bool)>,
    writes: usize,
    /// Folders that were deleted and made again. zotero.org tells nobody that their papers were
    /// taken out, so a program that missed the deletion goes on listing them.
    remade: BTreeSet<String>,
}

impl Server {
    /// A field that is left out stays as it is.
    fn put(&mut self, change: &Object) -> i64 {
        self.version += 1;
        self.writes += 1;
        let key = text(change, "key").to_owned();
        if self.deleted.remove(&key).is_some_and(|(_, folder)| folder) {
            self.remade.insert(key.clone());
        }
        let (version, data) = self.objects.entry(key).or_default();
        for (field, value) in change {
            data.insert(field.clone(), value.clone());
        }
        *version = self.version;
        data.insert("version".to_owned(), json!(self.version));
        // A collection that does not exist (any more) is not kept.
        let known: BTreeSet<String> =
            self.objects.iter().filter(|o| is_collection(&o.1.1)).map(|o| o.0.clone()).collect();
        let (_, data) = self.objects.get_mut(text(change, "key")).unwrap();
        if let Some(Value::Array(list)) = data.get_mut("collections") {
            list.retain(|c| known.contains(c.as_str().unwrap()));
        }
        self.version
    }

    /// Folders that are still in a deleted folder go too, and nobody hears of that: programs are
    /// expected to name them.
    fn remove(&mut self, key: &str) {
        let Some((_, data)) = self.objects.remove(key) else { return };
        self.version += 1;
        self.writes += 1;
        self.deleted.insert(key.to_owned(), (self.version, is_collection(&data)));
        for child in self.children(key) {
            self.remove(&child);
            if is_collection(&data) {
                self.deleted.remove(&child);
            }
        }
        for (_, data) in self.objects.values_mut() {
            change_list(data, "collections", json!(key), false);
        }
    }

    /// The parent and the folders that `change` names.
    fn has_what_is_named(&self, change: &Object) -> bool {
        let parents = [text(change, "parentItem"), text(change, "parentCollection")];
        let folders = change.get("collections").and_then(Value::as_array);
        let folders = folders.into_iter().flatten().filter_map(Value::as_str);
        parents.into_iter().filter(|k| !k.is_empty()).chain(folders).all(|k| self.objects.contains_key(k))
    }

    /// The notes of a paper, or the folders in a folder.
    fn children(&self, key: &str) -> Vec<String> {
        self.objects.iter().filter(|(_, (_, d))| is_in(d, key)).map(|o| o.0.clone()).collect()
    }

    /// The papers in a folder.
    fn members(&self, collection: &str) -> Vec<String> {
        let listed = |d: &Object| d.get("collections").and_then(Value::as_array).is_some_and(|l| l.contains(&json!(collection)));
        self.objects.iter().filter(|(_, (_, d))| listed(d)).map(|o| o.0.clone()).collect()
    }

    fn answer(&mut self, req: &HttpRequest) -> (u16, Value) {
        let (path, query) = req.url.split_once('?').unwrap_or((&req.url, ""));
        let param = |name: &str| {
            let found = query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('='));
            found.map(|v| v.replace("%2C", ","))
        };
        let collections = path.ends_with("/collections");
        if req.method != "GET" {
            let seen: i64 = req.headers["If-Unmodified-Since-Version"].parse().unwrap();
            if seen < self.version {
                return (412, json!("changed"));
            }
            if req.method == "DELETE" {
                let keys = param("itemKey").or(param("collectionKey")).unwrap();
                keys.split(',').for_each(|key| self.remove(key));
                return (204, Value::Null);
            }
            let sent: Vec<Object> = serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();
            let (mut done, mut refused) = (Map::new(), Map::new());
            for (i, change) in sent.iter().enumerate() {
                // An object that changed since the version the sender knows is not overwritten.
                let known = change.get("version").and_then(Value::as_i64).unwrap_or(0);
                let code = match self.objects.get(text(change, "key")) {
                    Some((version, _)) if *version > known => Some(412),
                    None if known > 0 => Some(404),
                    // Nor is one put into a paper or folder that does not exist.
                    _ if !self.has_what_is_named(change) => Some(409),
                    _ => None,
                };
                if let Some(code) = code {
                    refused.insert(i.to_string(), json!({ "key": change["key"], "code": code, "message": "refused" }));
                    continue;
                }
                let version = self.put(change);
                done.insert(i.to_string(), json!({ "key": change["key"], "version": version }));
            }
            return (200, json!({ "successful": done, "unchanged": {}, "failed": refused }));
        }
        let since: i64 = param("since").map_or(0, |v| v.parse().unwrap());
        if path.ends_with("/deleted") {
            let of = |kind: bool| -> Vec<&String> {
                self.deleted.iter().filter(|(_, d)| d.0 > since && d.1 == kind).map(|d| d.0).collect()
            };
            return (200, json!({ "items": of(false), "collections": of(true) }));
        }
        if let Some(collection) = path.strip_suffix("/items/top").and_then(|p| p.rsplit('/').next()) {
            return (200, json!(self.members(collection).join("\n")));
        }
        if let Some((_, folder)) = path.strip_suffix("/collections").and_then(|p| p.split_once("/collections/")) {
            return (200, json!(self.children(folder).join("\n")));
        }
        let mine = self.objects.iter().filter(|(_, (_, d))| is_collection(d) == collections);
        if param("format").is_some() {
            let versions: Map<String, Value> =
                mine.filter(|(_, (v, _))| *v > since).map(|(k, (v, _))| (k.clone(), json!(v))).collect();
            return (200, Value::Object(versions));
        }
        let keys = param("itemKey").or(param("collectionKey")).unwrap();
        let wanted: BTreeSet<&str> = keys.split(',').collect();
        let found = mine.filter(|(k, _)| wanted.contains(k.as_str()));
        (200, found.map(|(k, (v, d))| json!({ "key": k, "version": v, "data": d })).collect())
    }
}

fn edit_on_server(server: &mut Server, key: &str, change: impl FnOnce(&mut Object), now: &str) {
    let Some((_, data)) = server.objects.get(key) else { return };
    let mut data = data.clone();
    change(&mut data);
    data.insert("dateModified".to_owned(), json!(now));
    server.put(&data);
}

/// The connection to zotero.org.
struct Wire(Arc<Mutex<Server>>, faults::Trouble);

impl HttpBackend for Wire {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let trouble = self.1.at_request();
        if trouble == Some(faults::Wire::NotSent) {
            return Err(faults::error());
        }
        let mut server = self.0.lock().unwrap();
        if trouble == Some(faults::Wire::ServerError) {
            return Ok(HttpResponse { status: 500, headers: BTreeMap::new(), body: b"<html>".to_vec() });
        }
        if trouble == Some(faults::Wire::EditElsewhere) {
            edit_on_server(&mut server, faults::EDITED, |d| change_list(d, "tags", json!({ "tag": "meanwhile" }), true), &at(0));
        }
        if trouble == Some(faults::Wire::SameEditElsewhere) {
            edit_on_server(&mut server, faults::EDITED, |d| drop(d.insert("title".to_owned(), json!("new"))), &at(500));
        }
        let (status, body) = server.answer(&req);
        let mut body = match body {
            Value::String(text) => text.into_bytes(),
            body => serde_json::to_vec(&body).unwrap(),
        };
        match trouble {
            Some(faults::Wire::AnswerLost) => return Err(faults::error()),
            Some(faults::Wire::AnswerCut) => body.truncate(body.len() / 2),
            _ => {}
        }
        Ok(HttpResponse {
            status,
            headers: BTreeMap::from([("Last-Modified-Version".to_owned(), server.version.to_string())]),
            body,
        })
    }
}

/// An object in Zotero's own database.
#[derive(Clone)]
struct Held {
    data: Object,
    synced: bool,
    /// The version zotero.org last had, which Zotero keeps to combine changes.
    cached: Option<Object>,
    changed_at: i64,
}

#[derive(Clone, Default)]
struct Zotero {
    objects: BTreeMap<String, Held>,
    deleted: BTreeMap<String, (i64, bool)>,
    version: i64,
    clock: i64,
    writes: usize,
    /// Without an account Zotero has no sync of its own.
    account: Option<i64>,
}

impl Zotero {
    fn edit(&mut self, key: &str, change: impl FnOnce(&mut Object)) {
        self.clock += 1;
        let clock = self.clock;
        let Some(held) = self.objects.get_mut(key) else { return };
        change(&mut held.data);
        held.data.insert("dateModified".to_owned(), json!(at(clock)));
        held.synced = false;
        held.changed_at = clock;
    }

    fn remove(&mut self, key: &str, by_person: bool) {
        self.clock += 1;
        let Some(held) = self.objects.remove(key) else { return };
        if by_person {
            self.deleted.insert(key.to_owned(), (self.clock, is_collection(&held.data)));
        }
        let children = self.objects.iter().filter(|(_, h)| is_in(&h.data, key));
        for child in children.map(|c| c.0.clone()).collect::<Vec<_>>() {
            if by_person || !is_collection(&self.objects[&child].data) {
                self.remove(&child, by_person);
            } else {
                // zotero.org says itself which folders are gone.
                self.edit(&child, |d| drop(d.insert("parentCollection".to_owned(), json!(false))));
            }
        }
        for held in self.objects.values_mut() {
            change_list(&mut held.data, "collections", json!(key), false);
        }
    }

    /// Zotero's own sync with zotero.org.
    fn sync(&mut self, server: &mut Server) {
        if self.account.is_none() {
            return;
        }
        self.clock += 1;
        let news: Vec<(String, Object)> = server
            .objects
            .iter()
            .filter(|(_, (v, _))| *v > self.version)
            .map(|(k, (_, d))| (k.clone(), d.clone()))
            .collect();
        let back: Vec<String> = news.iter().filter(|(k, d)| is_collection(d) && self.deleted.contains_key(k)).map(|n| n.0.clone()).collect();
        for (key, theirs) in news {
            self.deleted.remove(&key);
            let kind = if is_collection(&theirs) { MergeKind::Collection } else { MergeKind::Item };
            let (data, synced) = match self.objects.get(&key) {
                Some(held) if !held.synced => {
                    let newer = text(&theirs, "dateModified") > text(&held.data, "dateModified");
                    let prefer = if newer { Side::Remote } else { Side::Local };
                    let merge = reconcile(kind, held.cached.as_ref(), &held.data, &theirs, prefer);
                    (merge.merged, !merge.local_changed)
                }
                _ => (theirs.clone(), true),
            };
            self.objects.insert(key, Held { data, synced, cached: Some(theirs), changed_at: self.clock });
        }
        // A folder that was deleted here and comes back gets its papers back.
        for folder in back {
            for key in server.members(&folder) {
                self.deleted.remove(&key);
                if let Some(held) = self.objects.get_mut(&key) {
                    change_list(&mut held.data, "collections", json!(folder), true);
                    held.changed_at = self.clock;
                } else {
                    let data = server.objects[&key].1.clone();
                    self.objects.insert(key, Held { cached: Some(data.clone()), data, synced: true, changed_at: self.clock });
                }
            }
        }
        let gone: Vec<String> =
            server.deleted.iter().filter(|(_, d)| d.0 > self.version).map(|d| d.0.clone()).collect();
        for key in gone {
            match self.objects.get_mut(&key) {
                // Changed here since: Zotero asks, and this person keeps it.
                Some(held) if !held.synced => {
                    held.cached = None;
                    if is_collection(&held.data) {
                        for held in self.objects.values_mut() {
                            let listed = held.data.get("collections").and_then(Value::as_array);
                            if listed.is_some_and(|list| list.contains(&json!(key))) {
                                held.synced = false;
                                if let Some(cached) = &mut held.cached {
                                    change_list(cached, "collections", json!(key), false);
                                }
                            }
                        }
                    }
                }
                Some(_) => self.remove(&key, false),
                None => {
                    self.deleted.remove(&key);
                }
            }
        }
        // A folder that was put into one that is deleted here comes out, or it would go too.
        let folders: BTreeSet<String> =
            self.objects.iter().filter(|(_, h)| is_collection(&h.data)).map(|o| o.0.clone()).collect();
        for held in self.objects.values_mut() {
            let parent = text(&held.data, "parentCollection");
            if !parent.is_empty() && !folders.contains(parent) {
                held.data.insert("parentCollection".to_owned(), json!(false));
                held.synced = false;
                held.changed_at = self.clock;
            }
        }
        // Collections first, then parents, then children, as Zotero does.
        let mut unsent: Vec<String> =
            self.objects.iter().filter(|(_, h)| !h.synced).map(|o| o.0.clone()).collect();
        unsent.sort_by_key(|k| {
            let data = &self.objects[k].data;
            (!is_collection(data), !text(data, "parentItem").is_empty())
        });
        for key in unsent {
            let held = self.objects.get_mut(&key).unwrap();
            if held.cached.as_ref().is_none_or(|cached| !same_version(cached, &held.data)) {
                let change = match &held.cached {
                    Some(cached) if server.objects.contains_key(&key) => patch(cached, &held.data),
                    _ => held.data.clone(),
                };
                let version = server.put(&change);
                held.data = server.objects[&key].1.clone();
                held.data.insert("version".to_owned(), json!(version));
                held.cached = Some(held.data.clone());
                held.changed_at = self.clock;
            }
            held.synced = true;
        }
        // Zotero clears its log of deletions once zotero.org has them.
        // It names what was in a folder before the folder.
        let gone = std::mem::take(&mut self.deleted);
        for key in gone.keys() {
            server.children(key).iter().filter(|child| gone.contains_key(*child)).for_each(|child| server.remove(child));
            server.remove(key);
        }
        self.version = server.version;
        // Zotero does not keep a child without its parent, or a paper in a collection that is gone.
        let known: BTreeSet<String> = self.objects.keys().cloned().collect();
        self.objects.retain(|_, h| text(&h.data, "parentItem").is_empty() || known.contains(text(&h.data, "parentItem")));
        for held in self.objects.values_mut() {
            if let Some(Value::Array(list)) = held.data.get_mut("collections") {
                list.retain(|c| known.contains(c.as_str().unwrap()));
            }
        }
    }
}

/// Zotero's database file.
struct Disk(Rc<RefCell<Zotero>>, faults::Trouble);

impl ZoteroReader for Disk {
    fn changes_since_with_known(&self, since: Option<&str>, known: Option<&KnownKeys>) -> CoreResult<ZoteroChanges> {
        let zotero = self.0.borrow();
        let since = since.unwrap_or("");
        let kind = |collection: bool| if collection { EntityType::Collection } else { EntityType::Item };
        let new = |tick: i64| at(tick).as_str() > since;
        let upserts = zotero.objects.iter().filter(|(_, h)| new(h.changed_at));
        let deletes = zotero.deleted.iter().filter(|(_, d)| new(d.0));
        let lost = |keys: &std::collections::HashSet<String>, kind: EntityType| -> Vec<ZoteroDelete> {
            keys.iter()
                .filter(|k| !zotero.objects.contains_key(*k) && !zotero.deleted.contains_key(*k))
                .map(|k| ZoteroDelete { entity_type: kind, key: k.clone() })
                .collect()
        };
        Ok(ZoteroChanges {
            at: at(zotero.clock),
            upserts: upserts
                .map(|(key, held)| ZoteroUpsert {
                    entity_type: kind(is_collection(&held.data)),
                    key: key.clone(),
                    data: {
                        let mut data = held.data.clone();
                        data.insert("synced".to_owned(), json!(i32::from(held.synced)));
                        data
                    },
                    date_modified: at(held.changed_at),
                    cached: held.cached.clone().filter(|_| !held.synced),
                })
                .collect(),
            deletes: deletes.map(|(k, d)| ZoteroDelete { entity_type: kind(d.1), key: k.clone() }).collect(),
            missing: known.map(|k| {
                let mut all = lost(&k.item, EntityType::Item);
                all.extend(lost(&k.collection, EntityType::Collection));
                all
            }),
            database: "db".to_owned(),
            account: zotero.account,
        })
    }
}

impl ZoteroWriter for Disk {
    fn can_write(&self) -> CoreResult<bool> {
        Ok(true)
    }

    fn apply(&self, writes: &[ZoteroWrite]) -> CoreResult<ZoteroApplyOutput> {
        let trouble = self.1.at_zotero_write();
        if trouble == Some(faults::Disk::NotWritten) {
            return Err(faults::error());
        }
        let mut zotero = self.0.borrow_mut();
        let mut results: Vec<ZoteroWriteResult> = Vec::new();
        for write in writes {
            zotero.clock += 1;
            zotero.writes += 1;
            let clock = zotero.clock;
            let changed_at = zotero.objects.get(&write.key).map(|h| at(h.changed_at));
            let overtaken = write.baseline.is_some() && write.op == WriteOp::Upsert && changed_at > write.baseline;
            // Zinc's writer refuses what is in a paper or folder that Zotero no longer has.
            let data = write.data.as_ref().filter(|_| write.op == WriteOp::Upsert);
            let parents = data.map(|d| [text(d, "parentItem"), text(d, "parentCollection")]).unwrap_or_default();
            let orphan = parents.iter().any(|p| !p.is_empty() && !zotero.objects.contains_key(*p));
            if !overtaken && !orphan {
                match write.op {
                    WriteOp::Erase => zotero.remove(&write.key, true),
                    WriteOp::Upsert => {
                        let mut data = write.data.clone().unwrap();
                        let old = zotero.objects.remove(&write.key);
                        for kept in ["version", "deleted"] {
                            data.remove(kept);
                            if let Some(value) = old.as_ref().and_then(|o| o.data.get(kept)) {
                                data.insert(kept.to_owned(), value.clone());
                            }
                        }
                        // Its database cannot hold a folder of a paper that does not exist.
                        if let Some(Value::Array(list)) = data.get_mut("collections") {
                            list.retain(|c| c.as_str().is_some_and(|c| zotero.objects.contains_key(c)));
                        }
                        let cached = old.and_then(|o| o.cached);
                        zotero.deleted.remove(&write.key);
                        zotero.objects.insert(write.key.clone(), Held { data, synced: false, cached, changed_at: clock });
                    }
                    WriteOp::Trash | WriteOp::Restore => {
                        let held = zotero.objects.get_mut(&write.key).unwrap();
                        held.data.insert("deleted".to_owned(), json!(i32::from(write.op == WriteOp::Trash)));
                        held.changed_at = clock;
                        held.synced = false;
                    }
                }
            }
            results.push(ZoteroWriteResult {
                key: write.key.clone(),
                ok: !overtaken && !orphan,
                error: if orphan { Some("parent not found".to_owned()) } else { overtaken.then(|| BASELINE_CHANGED.to_owned()) },
                path: None,
                changed: None,
                date_modified: Some(at(clock)),
            });
        }
        if trouble == Some(faults::Disk::StoppedAfter) {
            return Err(faults::error());
        }
        Ok(ZoteroApplyOutput { backup_path: String::new(), results })
    }
}

struct World {
    zinc: faults::Library,
    trouble: faults::Trouble,
    service: SyncService,
    client: ZoteroWebClient,
    server: Arc<Mutex<Server>>,
    zotero: Rc<RefCell<Zotero>>,
    random: u64,
    tick: i64,
}

const TITLE: usize = 0;
const VOLUME: usize = 1;
const PAGES: usize = 2;
const FIELDS: [&str; 3] = ["title", "volume", "pages"];

fn zotero_service(zinc: &faults::Library, zotero: &Rc<RefCell<Zotero>>, trouble: &faults::Trouble) -> SyncService {
    SyncService::new(
        zinc,
        SyncOptions::new("/nowhere"),
        Box::new(Disk(zotero.clone(), trouble.clone())),
        Box::new(Disk(zotero.clone(), trouble.clone())),
        Some(Box::new(|| false)),
        None,
        None,
    )
}

fn web_client() -> ZoteroWebClient {
    let mut options = ClientOptions::with_key_getter(Arc::new(|| Ok(Some("key".to_owned()))));
    options.base = Arc::new(|| "http://server".to_owned());
    options.sleep = Arc::new(|_| {});
    ZoteroWebClient::new(options)
}

fn connect(zinc: &faults::Library) {
    set_sync_mode(zinc, SyncModeName::ZoteroOrg).unwrap();
    set_state(zinc, "web_bound_user_id", Some(&USER.to_string())).unwrap();
    set_state(zinc, "enabled", Some("1")).unwrap();
}

impl World {
    fn new(seed: u64, account: Option<i64>) -> Self {
        Self::with(seed, account, faults::Library::in_memory())
    }

    fn with(seed: u64, account: Option<i64>, zinc: faults::Library) -> Self {
        let mut server = Server::default();
        for c in 0..3 {
            server.put(&object(json!({ "key": format!("COLL000{c}"), "name": format!("C{c}"), "parentCollection": false })));
        }
        for i in 0..5 {
            server.put(&object(json!({
                "key": format!("ITEM000{i}"), "itemType": "journalArticle", "title": "t", "volume": "v", "pages": "p",
                "tags": [{ "tag": "start" }], "collections": ["COLL0000"], "relations": {}, "dateModified": at(0),
                "dateAdded": at(0)
            })));
        }
        server.put(&object(json!({
            "key": "NOTE0000", "itemType": "note", "note": "<p>n</p>", "parentItem": "ITEM0000", "tags": [],
            "relations": {}, "dateModified": at(0), "dateAdded": at(0)
        })));
        let mut zotero = Zotero { account, ..Default::default() };
        zotero.sync(&mut server);
        let server = Arc::new(Mutex::new(server));
        let zotero = Rc::new(RefCell::new(zotero));
        connect(&zinc);
        let trouble = faults::Trouble::default();
        let service = zotero_service(&zinc, &zotero, &trouble);
        Self { zinc, trouble, service, client: web_client(), server, zotero, random: seed | 1, tick: 10 }
    }

    fn pick(&mut self, n: usize) -> usize {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        usize::try_from(self.random >> 33).unwrap() % n
    }

    fn sync_with_zotero_org(&self) {
        self.try_zotero_org().unwrap();
    }

    /// Sends without reading first.
    fn push_only(&self) -> CoreResult<()> {
        let now = at(self.tick);
        push_once(&PushContext {
            db: &self.zinc, fs: &NativeFs, http: &Wire(self.server.clone(), self.trouble.clone()), client: &self.client,
            user_id: USER, ref_lib: None, data_dir: "/nowhere", own_storage_dir: None, files_config: None,
            zotero_base: None, now_iso: Some(&now),
        })
        .map(drop)
    }

    fn try_zotero_org(&self) -> CoreResult<()> {
        let (db, http, client) = (&self.zinc, &Wire(self.server.clone(), self.trouble.clone()), &self.client);
        let now = at(self.tick);
        let pull = PullContext {
            db, fs: &NativeFs, http, client, user_id: USER, ref_lib: None, data_dir: "/nowhere",
            files_config: None, zotero_base: None, now_iso: Some(&now),
        };
        let push = PushContext {
            db, fs: &NativeFs, http, client, user_id: USER, ref_lib: None, data_dir: "/nowhere",
            own_storage_dir: None, files_config: None, zotero_base: None, now_iso: Some(&now),
        };
        pull_once(&pull)?;
        match push_once(&push) {
            Err(e) if is_precondition_failed(&e) => {
                pull_once(&pull)?;
                push_once(&push)?;
            }
            other => drop(other?),
        }
        Ok(())
    }

    fn read_zotero(&self) {
        self.service.pull(&self.zinc).unwrap();
        self.no_error("pull_error");
    }

    fn write_zotero(&self) {
        self.service.push(&self.zinc).unwrap();
        assert_eq!(self.state("paused"), None, "{:?}", self.state("push_error"));
    }

    fn state(&self, name: &str) -> Option<String> {
        let rows = self.zinc.query_rows("SELECT value FROM sync_state WHERE name = ?", &[SqlValue::Text(name.into())]);
        rows.unwrap().first().and_then(|r| r.get_str("value").map(str::to_owned))
    }

    fn no_error(&self, name: &str) {
        assert_eq!(self.state(name), None, "{name}");
    }

    fn some_sync(&mut self) {
        if self.zinc.is_file() {
            return self.sync_with_trouble();
        }
        let which = self.pick(4);
        self.trace(None, ["zotero.org", "read Zotero", "read and write Zotero", "Zotero's own sync"][which]);
        match which {
            0 => self.sync_with_zotero_org(),
            1 => self.read_zotero(),
            // The app always reads before it writes.
            2 => {
                self.read_zotero();
                self.write_zotero();
            }
            _ => self.zotero.borrow_mut().sync(&mut self.server.lock().unwrap()),
        }
    }

    fn sql(&self, sql: &str, params: &[&str]) {
        let params: Vec<SqlValue> = params.iter().map(|p| SqlValue::Text((*p).to_owned())).collect();
        self.zinc.execute(sql, &params).unwrap();
    }

    /// `side` changes `field` of an item: 0 is Zinc, 1 is Zotero, 2 is another computer.
    fn set(&mut self, side: usize, key: &str, field: &str, value: &str) {
        self.trace(Some(key), &format!("side {side}: {field} = {value}"));
        self.tick += 1;
        let now = at(self.tick);
        match side {
            0 => self.sql(
                "UPDATE items SET data = json_set(data, '$.' || ?1, ?2, '$.dateModified', ?3), date_modified = ?3 WHERE key = ?4",
                &[field, value, &now, key],
            ),
            1 => self.zotero.borrow_mut().edit(key, |d| drop(d.insert(field.to_owned(), json!(value)))),
            _ => self.elsewhere(key, |d| drop(d.insert(field.to_owned(), json!(value)))),
        }
    }

    /// `ZN_SYNC_TRACE=ITEM0001` prints what becomes of one object, to look into a history that fails.
    fn trace(&self, key: Option<&str>, what: &str) {
        let Ok(wanted) = std::env::var("ZN_SYNC_TRACE") else { return };
        if key.is_some_and(|key| key != wanted) {
            return;
        }
        println!("{what}");
        for (name, side) in ["zinc", "zotero", "server"].iter().zip(self.views()) {
            println!("    {name}: {}", side.get(&wanted).unwrap_or(&Value::Null));
        }
        for queue in ["sync_outbox", "sync_pristine", "sync_sent", "zotero_outbox", "zotero_pristine", "zotero_sent", "zotero_shown", "websync_versions", "zotero_base"] {
            let sql = format!("SELECT * FROM {queue} WHERE key = ?");
            let rows = self.zinc.query_rows(&sql, &[SqlValue::Text(wanted.clone())]).unwrap_or_default();
            println!("    {queue}: {:?}", rows.iter().map(|r| r.values().to_vec()).collect::<Vec<_>>());
        }
    }

    fn elsewhere(&mut self, key: &str, change: impl FnOnce(&mut Object)) {
        edit_on_server(&mut self.server.lock().unwrap(), key, change, &at(self.tick));
    }

    fn tag(&mut self, side: usize, key: &str, tag: &str, add: bool) {
        self.trace(Some(key), &format!("side {side}: tag {tag} {add}"));
        self.tick += 1;
        let change = |d: &mut Object| change_list(d, "tags", json!({ "tag": tag }), add);
        match side {
            0 if add => self.sql(
                "INSERT OR IGNORE INTO item_tags(item_key, tag) SELECT key, ?2 FROM items WHERE key = ?1", &[key, tag]),
            0 => self.sql("DELETE FROM item_tags WHERE item_key = ? AND tag = ?", &[key, tag]),
            1 => self.zotero.borrow_mut().edit(key, change),
            _ => self.elsewhere(key, change),
        }
    }

    fn file(&mut self, side: usize, key: &str, collection: &str, add: bool) {
        self.trace(Some(key), &format!("side {side}: collection {collection} {add}"));
        self.tick += 1;
        let change = |d: &mut Object| change_list(d, "collections", json!(collection), add);
        match side {
            0 if add => self.sql(
                "INSERT OR IGNORE INTO collection_items(item_key, collection_key)
                 SELECT i.key, c.key FROM items i, collections c WHERE i.key = ? AND c.key = ?", &[key, collection]),
            0 => self.sql("DELETE FROM collection_items WHERE item_key = ? AND collection_key = ?", &[key, collection]),
            1 if self.zotero.borrow().objects.contains_key(collection) => self.zotero.borrow_mut().edit(key, change),
            1 => {}
            _ if self.server.lock().unwrap().objects.contains_key(collection) => self.elsewhere(key, change),
            _ => {}
        }
    }

    fn trash(&mut self, side: usize, key: &str, trashed: bool) {
        self.trace(Some(key), &format!("side {side}: trashed {trashed}"));
        self.tick += 1;
        let change = |d: &mut Object| drop(d.insert("deleted".to_owned(), json!(i32::from(trashed))));
        match side {
            0 => self.sql("UPDATE items SET deleted = CAST(? AS INTEGER) WHERE key = ?", &[if trashed { "1" } else { "0" }, key]),
            1 => self.zotero.borrow_mut().edit(key, change),
            _ => self.elsewhere(key, change),
        }
    }

    fn erase(&mut self, side: usize, key: &str) {
        self.trace(Some(key), &format!("side {side}: erase"));
        self.tick += 1;
        match side {
            0 => {
                self.sql("DELETE FROM items WHERE parent_key = ?", &[key]);
                self.sql("DELETE FROM items WHERE key = ?", &[key]);
                self.sql("DELETE FROM collections WHERE key = ?", &[key]);
            }
            1 => self.zotero.borrow_mut().remove(key, true),
            _ => {
                let mut server = self.server.lock().unwrap();
                for child in server.children(key) {
                    server.remove(&child);
                }
                server.remove(key);
            }
        }
    }

    /// Puts the third folder into the second one, or takes it out.
    fn nest(&mut self, side: usize, inside: bool) {
        self.trace(Some("COLL0002"), &format!("side {side}: inside COLL0001 {inside}"));
        self.tick += 1;
        let parent = if inside { json!("COLL0001") } else { json!(false) };
        let change = |d: &mut Object| drop(d.insert("parentCollection".to_owned(), parent));
        match side {
            0 if inside => self.sql(
                "UPDATE collections SET parent_key = 'COLL0001' WHERE key = 'COLL0002' AND EXISTS (SELECT 1 FROM collections WHERE key = 'COLL0001')", &[]),
            0 => self.sql("UPDATE collections SET parent_key = NULL WHERE key = 'COLL0002'", &[]),
            1 if !inside || self.zotero.borrow().objects.contains_key("COLL0001") => self.zotero.borrow_mut().edit("COLL0002", change),
            1 => {}
            _ if !inside || self.server.lock().unwrap().objects.contains_key("COLL0001") => self.elsewhere("COLL0002", change),
            _ => {}
        }
    }

    fn rename(&mut self, side: usize, collection: &str, name: &str) {
        self.trace(Some(collection), &format!("side {side}: name = {name}"));
        self.tick += 1;
        let change = |d: &mut Object| drop(d.insert("name".to_owned(), json!(name)));
        match side {
            0 => self.sql("UPDATE collections SET name = ? WHERE key = ?", &[name, collection]),
            1 => self.zotero.borrow_mut().edit(collection, change),
            _ => self.elsewhere(collection, change),
        }
    }

    fn create(&mut self, side: usize, key: &str) {
        self.trace(Some(key), &format!("side {side}: create"));
        self.tick += 1;
        let now = at(self.tick);
        let data = object(json!({
            "key": key, "itemType": "journalArticle", "title": key, "volume": "v", "pages": "p", "tags": [],
            "collections": [], "relations": {}, "dateModified": now, "dateAdded": now
        }));
        match side {
            0 => self.sql(
                "INSERT INTO items(key, item_type, title, data, date_added, date_modified) VALUES(?1, 'journalArticle', ?1, ?2, ?3, ?3)",
                &[key, &serde_json::to_string(&data).unwrap(), &now],
            ),
            1 => {
                let mut zotero = self.zotero.borrow_mut();
                zotero.clock += 1;
                let changed_at = zotero.clock;
                zotero.objects.insert(key.to_owned(), Held { data, synced: false, cached: None, changed_at });
            }
            _ => drop(self.server.lock().unwrap().put(&data)),
        }
    }

    /// What each side holds, in one form.
    fn views(&self) -> [BTreeMap<String, Value>; 3] {
        let plain = |data: &Object| {
            let mut out = Object::new();
            for field in ["title", "volume", "pages", "note", "name", "parentItem", "parentCollection", "itemType", "dateAdded"] {
                if !text(data, field).is_empty() {
                    out.insert(field.to_owned(), data[field].clone());
                }
            }
            let mut list = |field: &str, of: fn(&Value) -> String| {
                let values = data.get(field).and_then(Value::as_array);
                let mut names: Vec<String> = values.into_iter().flatten().map(of).collect();
                names.sort();
                if !names.is_empty() {
                    out.insert(field.to_owned(), json!(names));
                }
            };
            list("tags", |v| v["tag"].as_str().unwrap().to_owned());
            list("collections", |v| v.as_str().unwrap().to_owned());
            if data.get("deleted").is_some_and(|d| *d != json!(0) && *d != json!(false) && !d.is_null()) {
                out.insert("deleted".to_owned(), json!(1));
            }
            Value::Object(out)
        };
        let mut zinc = BTreeMap::new();
        for (sql, from) in [(zn_db::migrations::ITEM_VERSION_SQL, "items"), (zn_db::migrations::COLLECTION_VERSION_SQL, "collections")] {
            for row in self.zinc.query_rows(&format!("SELECT key FROM {from}"), &[]).unwrap() {
                let key = row.get_str("key").unwrap();
                let found = self.zinc.query_rows(&sql.replace("?key", "?"), &[SqlValue::Text(key.to_owned())]).unwrap();
                let data: Object = serde_json::from_str(found[0].get_str("json").unwrap()).unwrap();
                zinc.insert(key.to_owned(), plain(&data));
            }
        }
        let server = self.server.lock().unwrap();
        let zotero = self.zotero.borrow();
        [
            zinc,
            zotero.objects.iter().map(|(k, h)| (k.clone(), plain(&h.data))).collect(),
            server.objects.iter().map(|(k, (_, d))| (k.clone(), plain(d))).collect(),
        ]
    }

    /// Syncs until nobody has anything to say, and checks that all three agree.
    fn settle(&mut self) -> BTreeMap<String, Value> {
        for round in 0..12 {
            let before = (self.server.lock().unwrap().writes, self.zotero.borrow().writes);
            self.trace(None, "settle: zotero.org");
            self.sync_with_zotero_org();
            self.trace(None, "settle: read Zotero");
            self.read_zotero();
            self.trace(None, "settle: write Zotero");
            self.write_zotero();
            self.trace(None, "settle: Zotero's own sync");
            self.zotero.borrow_mut().sync(&mut self.server.lock().unwrap());
            self.trace(None, "settle: read Zotero");
            self.read_zotero();
            self.trace(None, "settle: zotero.org");
            self.sync_with_zotero_org();
            self.trace(None, "settle: end of round");
            let after = (self.server.lock().unwrap().writes, self.zotero.borrow().writes);
            if before == after {
                let [zinc, zotero, server] = self.views();
                for (name, side) in [("Zinc", &zinc), ("Zotero", &zotero)] {
                    for key in side.keys().chain(server.keys()) {
                        // Zotero's own sync is between Zotero and zotero.org alone. Zinc shows what Zotero has,
                        // also a paper that zotero.org dropped from a remade folder without telling.
                        let own = self.zotero.borrow().account.is_some();
                        let mut remade = self.server.lock().unwrap().remade.clone();
                        if name == "Zinc" {
                            let lists = |side: &BTreeMap<String, Value>, c: &String| {
                                let list = side.get(key).and_then(|d| d.get("collections")?.as_array());
                                list.is_some_and(|l| l.contains(&json!(c)))
                            };
                            remade.retain(|c| lists(&zotero, c) && !lists(&server, c));
                        }
                        let seen = |side: &BTreeMap<String, Value>| {
                            let mut data = side.get(key).cloned();
                            if own && let Some(list) = data.as_mut().and_then(|d| d.get_mut("collections")?.as_array_mut()) {
                                list.retain(|c| !remade.contains(c.as_str().unwrap()));
                            }
                            if own && let Some(Value::Object(d)) = &mut data {
                                d.retain(|_, v| v.as_array().is_none_or(|l| !l.is_empty()));
                            }
                            data
                        };
                        assert_eq!(seen(side), seen(&server), "{key}: {name}, then zotero.org, after round {round}");
                    }
                }
                // With a shared account nothing is written into Zotero, and what waits for it is only a note.
                let shared = self.zotero.borrow().account.is_some();
                for queue in ["sync_outbox", "zotero_outbox"].into_iter().take(if shared { 1 } else { 2 }) {
                    let left = self.zinc.query_rows(&format!(
                        "SELECT q.type, q.key, q.op, p.data was, i.data now FROM {queue} q
                         LEFT JOIN {} p ON p.key = q.key LEFT JOIN items i ON i.key = q.key",
                        queue.replace("outbox", "pristine")), &[]).unwrap();
                    assert!(left.is_empty(), "{queue} still has {left:?}");
                }
                self.no_error("pull_incomplete");
                return server;
            }
        }
        panic!("the three sides never stop sending");
    }
}

/// Zotero with the same account, then without one.
///
/// `ZN_SYNC_SEEDS=1000-2000` tries other histories than the usual ones.
fn seeds(n: u64) -> impl Iterator<Item = (u64, Option<i64>)> {
    let asked = std::env::var("ZN_SYNC_SEEDS").ok();
    let (from, to) = asked.as_deref().and_then(|s| s.split_once('-')).map_or((1, n), |(from, to)| {
        (from.parse().unwrap(), to.parse().unwrap())
    });
    (from..=to).flat_map(|seed| [(seed, Some(USER)), (seed, None)])
}

/// Runs every history, also after one that fails, so that a long run names all of them.
fn each_history(n: u64, run: impl Fn(u64, Option<i64>)) {
    let fails = |(seed, account): &(u64, Option<i64>)| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(*seed, *account))).is_err()
    };
    let failed: Vec<_> = seeds(n).filter(fails).collect();
    assert!(failed.is_empty(), "{} histories failed: {failed:?}", failed.len());
}

/// Each side has a field and a tag of its own, so no edit contradicts another: all must survive.
#[test]
fn edits_on_all_three_sides_all_survive() {
    each_history(25, |seed, account| no_edit_is_lost(World::new(seed * 7919, account), seed, account));
}

fn no_edit_is_lost(mut world: World, seed: u64, account: Option<i64>) {
    {
        world.settle();
        let mut wanted: BTreeMap<(String, usize), String> = BTreeMap::new();
        let mut tags: BTreeMap<(String, String), bool> = BTreeMap::new();
        let mut filed: BTreeMap<(String, String), bool> = BTreeMap::new();
        for step in 0..40 {
            let side = world.pick(3);
            let key = format!("ITEM000{}", world.pick(5));
            match world.pick(6) {
                0 | 1 => {
                    let value = format!("{side}-{step}");
                    world.set(side, &key, FIELDS[[TITLE, VOLUME, PAGES][side]], &value);
                    wanted.insert((key, side), value);
                }
                2 => {
                    let (tag, add) = (format!("tag{side}"), world.pick(3) > 0);
                    world.tag(side, &key, &tag, add);
                    tags.insert((key, tag), add);
                }
                3 => {
                    let (collection, add) = (format!("COLL000{side}"), world.pick(3) > 0);
                    world.file(side, &key, &collection, add);
                    filed.insert((key, collection), add);
                }
                _ => world.some_sync(),
            }
        }
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| world.settle()));
        let end = end.unwrap_or_else(|_| panic!("seed {seed} {account:?}"));
        for ((key, side), value) in wanted {
            assert_eq!(end[&key][FIELDS[side]], json!(value), "seed {seed} {account:?}: {key} lost an edit of side {side}");
        }
        for (field, all) in [("tags", tags), ("collections", filed)] {
            for ((key, name), there) in all {
                let has = end[&key][field].as_array().is_some_and(|l| l.contains(&json!(name)));
                assert_eq!(has, there, "seed {seed} {account:?}: {field} of {key}: {name}");
            }
        }
    }
}

/// Anything goes, including contradictions, trash and deletions: all three must still agree.
#[test]
fn any_mix_of_changes_ends_with_three_equal_libraries() {
    each_history(40, |seed, account| all_three_agree(World::new(seed * 104_729, account), seed, account));
}

fn all_three_agree(mut world: World, seed: u64, account: Option<i64>) {
    {
        world.settle();
        let mut made = 0;
        for step in 0..50 {
            let side = world.pick(3);
            let key = format!("ITEM000{}", world.pick(5));
            let collection = format!("COLL000{}", world.pick(3));
            match world.pick(12) {
                0 | 1 => {
                    let field = FIELDS[world.pick(3)];
                    world.set(side, &key, field, &format!("{side}-{step}"));
                }
                2 => world.set(side, "NOTE0000", "note", &format!("<p>{side}-{step}</p>")),
                3 => {
                    let add = world.pick(2) == 0;
                    world.tag(side, &key, "shared", add);
                }
                4 => {
                    let add = world.pick(2) == 0;
                    world.file(side, &key, &collection, add);
                }
                5 => {
                    let trashed = world.pick(2) == 0;
                    world.trash(side, &key, trashed);
                }
                6 if world.pick(3) == 0 => world.erase(side, &key),
                7 if world.pick(4) == 0 => world.erase(side, &collection),
                8 if made < 9 => {
                    made += 1;
                    world.create(side, &format!("NEWI000{made}"));
                }
                11 if world.pick(2) == 0 => world.set(side, &key, "dateAdded", &at(100 + i64::from(step))),
                10 if world.pick(4) == 0 => world.rename(side, &collection, &format!("{side}-{step}")),
                9 if world.pick(3) == 0 => {
                    let inside = world.pick(3) > 0;
                    world.nest(side, inside);
                }
                _ => world.some_sync(),
            }
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| world.settle()));
        assert!(result.is_ok(), "seed {seed} {account:?}");
    }
}

/// A plugin sets when a paper was added. Zotero and the other computers get the date, and Zinc gets theirs.
#[test]
fn a_new_date_added_reaches_all_three() {
    for account in [Some(USER), None] {
        for side in 0..3 {
            let mut world = World::new(3, account);
            world.settle();
            world.set(side, "ITEM0001", "dateAdded", &at(500));
            // Somebody else changes another field at the same time.
            world.set((side + 1) % 3, "ITEM0001", "volume", "7");
            world.settle();
            for view in world.views() {
                assert_eq!(view["ITEM0001"]["dateAdded"], json!(at(500)), "side {side} {account:?}");
                assert_eq!(view["ITEM0001"]["volume"], "7", "side {side} {account:?}");
            }
        }
    }
}

/// Zotero takes a tag off, thinks better of it, and syncs: for zotero.org nothing happened. Zinc
/// showed the removal in the meantime, and must not send it.
#[test]
fn a_change_that_zotero_gave_up_is_not_sent() {
    let mut world = World::new(5, Some(USER));
    world.settle();
    world.tag(1, "ITEM0001", "start", false);
    world.read_zotero();
    world.set(0, "ITEM0001", "title", "new");
    world.tag(1, "ITEM0001", "start", true);
    world.zotero.borrow_mut().sync(&mut world.server.lock().unwrap());
    world.read_zotero();
    world.tag(0, "ITEM0001", "mine", true);
    let end = world.settle();
    assert_eq!(end["ITEM0001"]["tags"], json!(["mine", "start"]));
    assert_eq!(end["ITEM0001"]["title"], json!("new"));
}

/// The same while Zinc has sent something of its own, so that Zotero is a version behind.
#[test]
fn a_change_that_zotero_gave_up_is_not_sent_later() {
    let mut world = World::new(5, Some(USER));
    world.settle();
    world.tag(1, "ITEM0001", "tried", true);
    world.read_zotero();
    world.tag(1, "ITEM0001", "tried", false);
    world.zotero.borrow_mut().sync(&mut world.server.lock().unwrap());
    world.set(0, "ITEM0001", "title", "new");
    world.sync_with_zotero_org();
    world.read_zotero();
    world.tag(0, "ITEM0001", "mine", true);
    let end = world.settle();
    assert_eq!(end["ITEM0001"]["tags"], json!(["mine", "start"]));
    assert_eq!(end["ITEM0001"]["title"], json!("new"));
}

/// Two folders are deleted here, and one was put into the other on zotero.org in the meantime.
/// Zotero has to hear of both.
#[test]
fn both_of_two_deleted_folders_go_everywhere() {
    let mut world = World::new(5, Some(USER));
    world.settle();
    world.erase(0, "COLL0001");
    world.erase(0, "COLL0002");
    world.nest(2, true);
    let end = world.settle();
    assert!(!end.contains_key("COLL0001") && !end.contains_key("COLL0002"));
}

/// A folder is moved into one that is deleted on the other side at the same time. Deleting a folder
/// deletes what is in it, but nobody asked for that here.
#[test]
fn a_folder_moved_into_a_deleted_one_is_kept() {
    for (account, by) in [(Some(USER), 2), (Some(USER), 1), (None, 2), (None, 1)] {
        let mut world = World::new(5, account);
        world.settle();
        world.nest(0, true);
        world.file(0, "ITEM0001", "COLL0002", true);
        world.erase(by, "COLL0001");
        let end = world.settle();
        assert!(!end.contains_key("COLL0001"), "{account:?} {by}");
        assert_eq!(end["COLL0002"], json!({ "name": "C2" }), "{account:?} {by}");
        assert_eq!(end["ITEM0001"]["collections"], json!(["COLL0000", "COLL0002"]), "{account:?} {by}");
    }
}

/// Zotero moves a folder out of another one, which zotero.org has not heard. Zinc shows that, and there
/// the other folder is deleted. zotero.org would delete both.
#[test]
fn a_folder_taken_out_in_zotero_survives_the_other_one() {
    let mut world = World::new(5, Some(USER));
    world.nest(2, true);
    world.settle();
    world.nest(1, false);
    world.read_zotero();
    world.erase(0, "COLL0001");
    world.sync_with_zotero_org();
    let end = world.settle();
    assert!(end.contains_key("COLL0002") && !end.contains_key("COLL0001"), "{end:?}");
}

/// Another program deletes a folder and names only that one. zotero.org deletes the one in it too.
#[test]
fn a_folder_that_went_unnamed_is_sent_again() {
    for account in [Some(USER), None] {
        let mut world = World::new(5, account);
        world.nest(2, true);
        world.file(2, "ITEM0001", "COLL0002", true);
        world.settle();
        world.server.lock().unwrap().remove("COLL0001");
        let end = world.settle();
        assert_eq!(end["COLL0002"], json!({ "name": "C2" }), "{account:?}");
        assert_eq!(end["ITEM0001"]["collections"], json!(["COLL0000", "COLL0002"]), "{account:?}");
    }
}

/// The same, while the folder in it was taken out here.
#[test]
fn a_folder_that_went_unnamed_while_it_was_moved_is_sent_again() {
    for account in [Some(USER), None] {
        let mut world = World::new(5, account);
        world.nest(2, true);
        world.file(2, "ITEM0001", "COLL0002", true);
        world.settle();
        world.nest(0, false);
        world.server.lock().unwrap().remove("COLL0001");
        let end = world.settle();
        assert_eq!(end["COLL0002"], json!({ "name": "C2" }), "{account:?}");
        assert_eq!(end["ITEM0001"]["collections"], json!(["COLL0000", "COLL0002"]), "{account:?}");
    }
}

/// A folder deleted here was renamed on both other sides, and comes back from Zotero first.
#[test]
fn a_folder_that_zotero_brings_back_keeps_its_papers() {
    let mut world = World::new(5, None);
    world.file(2, "ITEM0001", "COLL0002", true);
    world.settle();
    world.erase(0, "COLL0002");
    world.sql("UPDATE zotero_outbox SET at = '2026-01-01T00:00:00Z'", &[]);
    world.rename(1, "COLL0002", "new");
    world.rename(2, "COLL0002", "new");
    world.read_zotero();
    world.sync_with_zotero_org();
    assert_eq!(world.settle()["ITEM0001"]["collections"], json!(["COLL0000", "COLL0002"]));
}

/// Zotero sent a new paper to zotero.org, which Zinc has not read yet. A note for it is still only in Zotero.
#[test]
fn a_note_for_a_paper_that_is_not_here_yet_is_not_deleted() {
    let mut world = World::new(5, Some(USER));
    world.settle();
    world.create(1, "NEWI0001");
    world.zotero.borrow_mut().sync(&mut world.server.lock().unwrap());
    world.zotero.borrow_mut().clock += 1;
    let data = object(json!({
        "key": "NOTE0009", "itemType": "note", "note": "<p>mine</p>", "parentItem": "NEWI0001", "tags": [],
        "relations": {}, "dateModified": at(50), "dateAdded": at(50)
    }));
    let changed_at = world.zotero.borrow().clock;
    world.zotero.borrow_mut().objects.insert("NOTE0009".to_owned(), Held { data, synced: false, cached: None, changed_at });
    world.read_zotero();
    let waiting = world.zinc.query_rows("SELECT * FROM sync_outbox", &[]).unwrap();
    assert!(waiting.is_empty(), "{waiting:?}");
    assert!(world.settle().contains_key("NOTE0009"));
}

/// A PDF was deleted on zotero.org while its title was changed here. It is kept, and its file is new there.
#[test]
fn a_kept_attachment_sends_its_file_again() {
    let mut world = World::new(5, None);
    world.server.lock().unwrap().put(&object(json!({
        "key": "PDFF0001", "itemType": "attachment", "linkMode": "imported_file", "title": "PDF", "filename": "a.pdf",
        "contentType": "application/pdf", "md5": "abc", "mtime": 5, "parentItem": "ITEM0001", "tags": [], "relations": {},
        "dateModified": at(0), "dateAdded": at(0)
    })));
    world.sync_with_zotero_org();
    world.set(0, "PDFF0001", "title", "Mine");
    world.erase(2, "PDFF0001");
    world.sync_with_zotero_org();
    let row = world.zinc.query_rows("SELECT data FROM items WHERE key = 'PDFF0001'", &[]).unwrap();
    let data: Object = serde_json::from_str(row[0].get_str("data").unwrap()).unwrap();
    assert_eq!((data.get("md5"), data.get("mtime")), (None, None));
    assert_eq!(world.server.lock().unwrap().objects["PDFF0001"].1["title"], json!("Mine"));
}

/// Zinc has the papers from zotero.org, and meets Zotero for the first time. Zotero has a newer edit.
#[test]
fn a_newer_edit_in_zotero_survives_the_first_meeting() {
    let mut world = World::new(5, None);
    world.settle();
    world.set(1, "ITEM0001", "title", "newer");
    world.zinc = faults::Library::in_memory();
    connect(&world.zinc);
    world.service = zotero_service(&world.zinc, &world.zotero, &world.trouble);
    world.sync_with_zotero_org();
    assert_eq!(world.settle()["ITEM0001"]["title"], json!("newer"));
}

/// An old copy of Zotero's database lacks papers. That must not delete them on zotero.org.
#[test]
fn an_older_zotero_database_deletes_nothing() {
    let mut world = World::new(5, Some(USER));
    world.settle();
    {
        let mut zotero = world.zotero.borrow_mut();
        zotero.objects.remove("ITEM0001");
        zotero.objects.remove("COLL0002");
    }
    world.read_zotero();
    world.sync_with_zotero_org();
    let server = world.server.lock().unwrap();
    assert!(server.objects.contains_key("ITEM0001") && server.objects.contains_key("COLL0002"));
}

/// Zotero has not heard yet that a paper was deleted on zotero.org, and must not bring it back.
#[test]
fn a_paper_deleted_elsewhere_is_not_brought_back() {
    let mut world = World::new(5, Some(USER));
    world.sync_with_zotero_org();
    world.erase(2, "ITEM0001");
    world.sync_with_zotero_org();
    // The first read of Zotero, which still has the paper.
    world.read_zotero();
    world.sync_with_zotero_org();
    assert!(!world.server.lock().unwrap().objects.contains_key("ITEM0001"));
    assert!(!world.settle().contains_key("ITEM0001"));
}

#[test]
fn two_accounts_are_kept_apart() {
    let world = World::new(5, Some(USER));
    world.sync_with_zotero_org();
    set_state(&world.zinc, "web_bound_user_id", Some("8")).unwrap();
    world.service.pull(&world.zinc).unwrap();
    assert!(world.state("pull_error").unwrap().contains("different zotero.org accounts"));
    world.write_zotero();
    assert_eq!(world.zotero.borrow().writes, 0);
}
