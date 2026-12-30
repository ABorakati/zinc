//! My Library and two groups in one database, synced in any order, with requests and statements that
//! fail. Each must end as if it had been the only one.
//!
//! `each_library_ends_as_if_it_synced_alone` in `docs/spikes/verus-zn-sync/groups.rs` proves this for a
//! model. Here the real code does it twice: with the steps of all libraries, and with those of one.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use serde_json::json;
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse, SqlBackend, SqlValue};
use zn_db::db::libraries::{GroupInfo, upsert_group_library};
use zn_db::files::storage::NativeFs;
use zn_sync::websync::client::ZoteroWebClient;
use zn_sync::websync::library::{LibraryRef, group_ref, user_ref, web_versions};
use zn_sync::websync::pull::{PullContext, pull_once, retry_keys};
use zn_sync::websync::push::{PushContext, push_once};

use super::faults::{Library, Sql, Trouble, Wire as Fault};
use super::{Server, USER, Wire, at, change_list, connect, edit_on_server, object, web_client};

const GROUPS: [i64; 2] = [20, 30];

/// The key of an object of library 1, 2 or 3 starts with A, B or C.
fn letter(library: i64) -> char {
    char::from(b'@' + u8::try_from(library).unwrap())
}

/// How a sync goes.
#[derive(Clone, Copy, Debug)]
enum Goes {
    Well,
    Request(usize, Fault),
    Statement(usize, Sql),
}

#[derive(Clone, Copy, Debug)]
enum What {
    Edit(usize, usize),
    Elsewhere(usize, usize),
    Pull(Goes),
    Push(Goes),
}

/// zotero.org with a library for each prefix, and the connection to it.
struct ZoteroOrg {
    libraries: BTreeMap<String, Wire>,
}

impl HttpBackend for ZoteroOrg {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let path = req.url.strip_prefix("http://server").unwrap();
        let of = |(prefix, _): &(&String, &Wire)| path.strip_prefix(prefix.as_str()).is_some_and(|rest| rest.starts_with('/'));
        self.libraries.iter().find(of).unwrap().1.send(req)
    }
}

struct Computer {
    zinc: Library,
    zotero: ZoteroOrg,
    client: ZoteroWebClient,
    failed: usize,
}

impl Computer {
    fn new() -> Self {
        let zinc = Library::in_memory();
        connect(&zinc);
        for group_id in GROUPS {
            let group = GroupInfo { group_id, name: format!("G{group_id}"), editable: true, files_editable: true, version: 1 };
            upsert_group_library(&zinc, &group).unwrap();
        }
        let library = |id| {
            let (mut server, l) = (Server::default(), letter(id));
            for c in 0..2 {
                server.put(&object(json!({ "key": format!("{l}OLL000{c}"), "name": format!("{l}{c}"), "parentCollection": false })));
            }
            for i in 0..3 {
                server.put(&object(json!({
                    "key": format!("{l}TEM000{i}"), "itemType": "journalArticle", "title": "t", "volume": "v",
                    "tags": [{ "tag": "start" }], "collections": [format!("{l}OLL0000")], "relations": {},
                    "dateModified": at(0), "dateAdded": at(0)
                })));
            }
            (reference(id).prefix, Wire(Arc::new(Mutex::new(server)), Trouble::default()))
        };
        Self { zinc, zotero: ZoteroOrg { libraries: (1..=3).map(library).collect() }, client: web_client(), failed: 0 }
    }

    fn wire(&self, library: i64) -> &Wire {
        &self.zotero.libraries[&reference(library).prefix]
    }

    fn sql(&self, sql: &str, params: &[&str]) {
        let params: Vec<SqlValue> = params.iter().map(|p| SqlValue::Text((*p).to_owned())).collect();
        self.zinc.execute(sql, &params).unwrap();
    }

    fn step(&mut self, library: i64, what: What, tick: i64) {
        let (l, now) = (letter(library), at(tick));
        let item = |n: usize| format!("{l}TEM000{}", n % 4);
        let folder = |n: usize| format!("{l}OLL000{}", n % 2);
        match what {
            What::Edit(kind, n) => match kind {
                0 | 1 => self.sql(
                    "UPDATE items SET data = json_set(data, '$.' || ?1, ?2, '$.dateModified', ?2), date_modified = ?2 WHERE key = ?3",
                    &[["title", "volume"][kind], &now, &item(n)],
                ),
                2 => self.sql("INSERT OR IGNORE INTO item_tags(item_key, tag) SELECT key, ?2 FROM items WHERE key = ?1", &[&item(n), &now]),
                3 => self.sql("DELETE FROM collection_items WHERE item_key = ?", &[&item(n)]),
                4 => self.sql("UPDATE collections SET name = ? WHERE key = ?", &[&now, &folder(n)]),
                5 => self.sql("DELETE FROM collections WHERE key = ?", &[&folder(n)]),
                6 => {
                    // As `erase_items`: what hangs on a paper goes while its library can still be found.
                    let key = item(n);
                    for (table, column) in [("item_tags", "item_key"), ("collection_items", "item_key"), ("items", "key")] {
                        self.sql(&format!("DELETE FROM {table} WHERE {column} = ?"), &[&key]);
                    }
                    self.sql("DELETE FROM sync_outbox WHERE type = 'item' AND op <> 'delete' AND key = ? AND NOT EXISTS (SELECT 1 FROM items i WHERE i.key = sync_outbox.key)", &[&key]);
                }
                _ => {
                    let data = json!({
                        "key": item(3), "itemType": "journalArticle", "title": now, "tags": [], "collections": [],
                        "relations": {}, "dateModified": now, "dateAdded": now
                    });
                    self.sql(
                        "INSERT OR IGNORE INTO items(key, item_type, title, data, date_added, date_modified, library_id)
                         VALUES(?1, 'journalArticle', ?2, ?3, ?2, ?2, CAST(?4 AS INTEGER))",
                        &[&item(3), &now, &data.to_string(), &library.to_string()],
                    );
                }
            },
            What::Elsewhere(kind, n) => {
                let mut server = self.wire(library).0.lock().unwrap();
                match kind {
                    0 | 1 => edit_on_server(&mut server, &item(n), |d| drop(d.insert(["title", "volume"][kind].to_owned(), json!(now))), &now),
                    2 => edit_on_server(&mut server, &item(n), |d| change_list(d, "tags", json!({ "tag": now }), true), &now),
                    3 => edit_on_server(&mut server, &folder(n), |d| drop(d.insert("name".to_owned(), json!(now))), &now),
                    4 => server.remove(&folder(n)),
                    5 => server.remove(&item(n)),
                    // A note can arrive before its paper. Zinc then asks for it again (`retry_keys`).
                    6 => drop(server.put(&object(json!({
                        "key": format!("{l}OTE0000"), "itemType": "note", "note": now, "parentItem": format!("{l}APER000"),
                        "tags": [], "relations": {}, "dateModified": now, "dateAdded": now
                    })))),
                    _ => drop(server.put(&object(json!({
                        "key": format!("{l}APER000"), "itemType": "journalArticle", "title": now, "tags": [],
                        "collections": [], "relations": {}, "dateModified": now, "dateAdded": now
                    })))),
                }
            }
            What::Pull(goes) | What::Push(goes) => {
                match goes {
                    Goes::Well => {}
                    Goes::Request(n, what) => self.wire(library).1.will(n, what),
                    Goes::Statement(n, what) => self.zinc.will(n, what),
                }
                let (db, http, client, library) = (&self.zinc, &self.zotero, &self.client, Some(reference(library)));
                let ended = if matches!(what, What::Pull(_)) {
                    pull_once(&PullContext {
                        db, fs: &NativeFs, http, client, user_id: USER, ref_lib: library, data_dir: "/nowhere",
                        files_config: None, zotero_base: None, now_iso: Some(&now),
                    })
                    .map(drop)
                } else {
                    push_once(&PushContext {
                        db, fs: &NativeFs, http, client, user_id: USER, ref_lib: library, data_dir: "/nowhere",
                        own_storage_dir: None, files_config: None, zotero_base: None, now_iso: Some(&now),
                    })
                    .map(drop)
                };
                self.failed += usize::from(ended.is_err());
                self.zinc.will_not();
                for wire in self.zotero.libraries.values() {
                    wire.1.will_not();
                }
            }
        }
    }

    /// All that belongs to a library, here and on zotero.org. Queue numbers and times of the day are
    /// shared by all libraries, so they are left out.
    fn all_of(&self, library: i64) -> String {
        let mut all = String::new();
        for (table, columns, key) in [
            ("items", "key, parent_key, title, data, deleted, version, date_modified, library_id", "key"),
            ("collections", "key, name, parent_key, version, library_id", "key"),
            ("item_tags", "item_key, tag, type", "item_key"),
            ("collection_items", "item_key, collection_key", "item_key"),
            ("sync_outbox", "key, type, op, library_id", "key"),
            ("websync_versions", "key, type, version", "key"),
            ("sync_base", "key, type, date_modified", "key"),
            ("sync_pristine", "key, type, data", "key"),
            ("sync_sent", "key, type, data", "key"),
            ("sync_conflicts", "key, type, local, remote, resolved", "key"),
        ] {
            let sql = format!("SELECT {columns} FROM {table} WHERE {key} LIKE ? ORDER BY {columns}");
            for row in self.zinc.query_rows(&sql, &[SqlValue::Text(format!("{}%", letter(library)))]).unwrap() {
                writeln!(all, "{table}: {:?}", row.values().to_vec()).unwrap();
            }
        }
        let server = self.wire(library).0.lock().unwrap();
        writeln!(all, "{:?} {:?}", web_versions(&self.zinc, library).unwrap(), retry_keys(&self.zinc, library).unwrap()).unwrap();
        writeln!(all, "zotero.org: {} {:?} {:?}", server.version, server.objects, server.deleted).unwrap();
        all
    }
}

fn reference(library: i64) -> LibraryRef {
    if library == 1 { user_ref(USER) } else { group_ref(library, GROUPS[usize::try_from(library).unwrap() - 2]) }
}

/// Steps of all three libraries. A fault hits one request or statement of one sync.
fn history(mut random: u64) -> Vec<(i64, What)> {
    let mut pick = |n: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        usize::try_from(random >> 33).unwrap() % n
    };
    let mut steps: Vec<_> = (1..=3).map(|library| (library, What::Pull(Goes::Well))).collect();
    for _ in 0..36 {
        let library = i64::try_from(pick(3)).unwrap() + 1;
        let mut goes = || match pick(4) {
            0 => Goes::Request(pick(6), [Fault::NotSent, Fault::AnswerLost, Fault::AnswerCut, Fault::ServerError][pick(4)]),
            1 => Goes::Statement(pick(120), [Sql::Fails, Sql::DiskFull][pick(2)]),
            _ => Goes::Well,
        };
        let (pull, push) = (goes(), goes());
        steps.push((library, match pick(8) {
            0..=2 => What::Edit(pick(8), pick(8)),
            3 | 4 => What::Elsewhere(pick(8), pick(8)),
            5 | 6 => What::Pull(pull),
            _ => What::Push(push),
        }));
    }
    steps
}

#[test]
fn a_library_ends_as_if_it_had_synced_alone() {
    let (mut failed, mut sent, mut waiting) = (0, 0, 0);
    for seed in 1..=40_u64 {
        let steps = history(seed * 7919);
        let run = |of: &dyn Fn(i64) -> bool| {
            let mut computer = Computer::new();
            for (tick, &(library, what)) in (100..).zip(&steps) {
                if of(library) {
                    computer.step(library, what, tick);
                }
            }
            computer
        };
        let together = run(&|_| true);
        failed += together.failed;
        for library in 1..=3 {
            let alone = run(&|l| l == library);
            assert_eq!(together.all_of(library), alone.all_of(library), "seed {seed}, library {library}: together, then alone");
            sent += usize::from(together.wire(library).0.lock().unwrap().writes > 5);
            waiting += usize::from(!retry_keys(&together.zinc, library).unwrap().is_empty());
        }
    }
    let enough = failed > 40 && sent > 40 && waiting > 10;
    assert!(enough, "too little happens: {failed} syncs failed, {sent} libraries changed, {waiting} wait for a paper");
}
