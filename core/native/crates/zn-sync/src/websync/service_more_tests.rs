// More web-sync service tests, ported from `core/test/websync` (websync, data-safety, groups).
//
// This file is `include!`d at the end of `mod tests` in `service.rs`, so it shares that module's
// imports and its mock zotero.org (`FullMockHttp`, `MockServerState`, `MockGroupState`).

/// Wraps the mock and records every request: method, full URL and `If-Unmodified-Since-Version`.
struct Spy<'a> {
    inner: &'a FullMockHttp,
    log: Mutex<Vec<(String, String, Option<String>)>>,
}

impl<'a> Spy<'a> {
    fn new(inner: &'a FullMockHttp) -> Self {
        Self {
            inner,
            log: Mutex::new(Vec::new()),
        }
    }

    fn clear(&self) {
        self.log.lock().unwrap().clear();
    }

    fn calls(&self) -> Vec<(String, String, Option<String>)> {
        self.log.lock().unwrap().clone()
    }

    /// `(url, if-unmodified)` of every POST that writes items or collections.
    fn writes(&self) -> Vec<(String, Option<String>)> {
        self.calls()
            .into_iter()
            .filter(|(m, u, _)| {
                m == "POST"
                    && (u.contains("/items?")
                        || u.ends_with("/items")
                        || u.contains("/collections"))
                    && !u.contains("/file")
            })
            .map(|(_, u, i)| (u, i))
            .collect()
    }
}

impl HttpBackend for Spy<'_> {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let unmodified =
            header_ci(&req.headers, "if-unmodified-since-version").map(|s| s.to_string());
        self.log
            .lock()
            .unwrap()
            .push((req.method.clone(), req.url.clone(), unmodified));
        self.inner.send(req)
    }
}

/// A library, its mock server and a service wired together, in a throwaway data folder.
struct Rig {
    tmp: std::path::PathBuf,
    db: RusqliteBackend,
    http: FullMockHttp,
    svc: WebSyncService,
}

impl Rig {
    fn new(name: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp =
            std::env::temp_dir().join(format!("zn-websync-more-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let svc = WebSyncService::new(
            &db,
            WebSyncOptions {
                key_store: Some(Arc::new(MemoryKeyStore::new(None))),
                data_dir: Some(tmp.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );
        Self {
            tmp,
            db,
            http: FullMockHttp::new(),
            svc,
        }
    }

    fn connect(&self) {
        self.svc.set_key(&self.db, &self.http, "k").unwrap();
    }

    fn pull(&self, http: &dyn HttpBackend) {
        self.svc.pull(&self.db, &NativeFs, http);
    }

    fn push(&self, http: &dyn HttpBackend) {
        self.svc.push(&self.db, &NativeFs, http);
    }

    fn sync_now(&self, http: &dyn HttpBackend) -> WebSyncStatus {
        self.svc.sync_now(&self.db, &NativeFs, http).unwrap()
    }

    fn status(&self) -> WebSyncStatus {
        self.svc.status(&self.db).unwrap()
    }

    /// Puts an object on the My Library side of the mock server; returns its new version.
    fn put(&self, kind: &str, key: &str, fields: Value) -> i64 {
        self.http.state.lock().unwrap().put_user(
            kind,
            key,
            fields.as_object().cloned().unwrap_or_default(),
        )
    }

    fn add_group(&self, gid: i64, owner: i64, library_editing: &str) {
        self.http.state.lock().unwrap().groups.insert(
            gid,
            MockGroupState {
                version: 1,
                record_version: 1,
                name: format!("Group {gid}"),
                owner,
                library_editing: library_editing.into(),
                file_editing: "members".into(),
                objects: HashMap::new(),
                deleted: Vec::new(),
                files: HashMap::new(),
            },
        );
    }

    fn add_group_item(&self, gid: i64, key: &str, title: &str) -> i64 {
        let mut st = self.http.state.lock().unwrap();
        let g = st.groups.get_mut(&gid).unwrap();
        g.version += 1;
        let v = g.version;
        let mut m = Map::new();
        m.insert("key".into(), json!(key));
        m.insert("version".into(), json!(v));
        m.insert("itemType".into(), json!("journalArticle"));
        m.insert("title".into(), json!(title));
        m.insert("dateAdded".into(), json!("2026-01-01T00:00:00Z"));
        m.insert("dateModified".into(), json!("2026-06-01T10:00:00Z"));
        m.insert("tags".into(), json!([]));
        m.insert("collections".into(), json!([]));
        m.insert("relations".into(), json!({}));
        g.objects.insert(format!("item:{key}"), (v, m));
        v
    }

    fn remove_group_item(&self, gid: i64, key: &str) {
        let mut st = self.http.state.lock().unwrap();
        let g = st.groups.get_mut(&gid).unwrap();
        g.version += 1;
        let v = g.version;
        g.objects.remove(&format!("item:{key}"));
        g.deleted.push(("item".into(), key.into(), v));
    }

    fn remove_user_object(&self, kind: &str, key: &str) {
        let mut st = self.http.state.lock().unwrap();
        st.version += 1;
        let v = st.version;
        st.objects.remove(&format!("{kind}:{key}"));
        st.deleted.push((kind.into(), key.into(), v));
    }

    fn server_object(&self, kind: &str, key: &str) -> Option<(i64, Map<String, Value>)> {
        self.http
            .state
            .lock()
            .unwrap()
            .objects
            .get(&format!("{kind}:{key}"))
            .cloned()
    }

    fn group_object(&self, gid: i64, key: &str) -> Option<(i64, Map<String, Value>)> {
        self.http
            .state
            .lock()
            .unwrap()
            .groups
            .get(&gid)
            .and_then(|g| g.objects.get(&format!("item:{key}")).cloned())
    }

    fn group_lib(&self, gid: i64) -> i64 {
        self.db
            .query_rows(
                "SELECT id FROM libraries WHERE group_id = ?",
                &[SqlValue::Integer(gid)],
            )
            .unwrap()[0]
            .get_i64("id")
            .unwrap()
    }

    fn local_item(&self, key: &str, title: &str) {
        let mut m = Map::new();
        m.insert("key".into(), json!(key));
        m.insert("itemType".into(), json!("journalArticle"));
        m.insert("title".into(), json!(title));
        m.insert("dateAdded".into(), json!("2026-01-01T00:00:00Z"));
        m.insert("dateModified".into(), json!("2026-06-01T10:00:00Z"));
        m.insert("tags".into(), json!([]));
        m.insert("collections".into(), json!([]));
        m.insert("relations".into(), json!({}));
        zn_db::db::items::create_item(
            &self.db,
            &m,
            None,
            zn_db::db::items::CreateItemOptions {
                key: Some(key.into()),
                now_iso: Some("2026-01-01T00:00:00Z".into()),
            },
        )
        .unwrap();
    }

    /// An item written straight into a group library (the way a local edit there would be).
    fn local_group_item(&self, library_id: i64, key: &str, title: &str) {
        let data = json!({
            "key": key, "itemType": "journalArticle", "title": title,
            "dateAdded": "2026-01-01T00:00:00Z", "dateModified": "2026-06-01T10:00:00Z",
            "tags": [], "collections": [], "relations": {}
        });
        self.db
            .execute(
                "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id) VALUES(?, 'journalArticle', ?, ?, '2026-01-01T00:00:00Z', '2026-06-01T10:00:00Z', ?)",
                &[
                    SqlValue::Text(key.to_owned()),
                    SqlValue::Text(title.to_owned()),
                    SqlValue::Text(data.to_string()),
                    SqlValue::Integer(library_id),
                ],
            )
            .unwrap();
    }

    fn outbox_of(&self, library_id: i64) -> Vec<String> {
        self.db
            .query_rows(
                "SELECT type, key, op FROM sync_outbox WHERE library_id = ? ORDER BY seq",
                &[SqlValue::Integer(library_id)],
            )
            .unwrap()
            .iter()
            .map(|r| {
                format!(
                    "{}:{}:{}",
                    r.get_str("type").unwrap(),
                    r.get_str("key").unwrap(),
                    r.get_str("op").unwrap()
                )
            })
            .collect()
    }

    fn version_of(&self, kind: &str, key: &str) -> Option<i64> {
        self.db
            .query_rows(
                "SELECT version FROM websync_versions WHERE type = ? AND key = ?",
                &[
                    SqlValue::Text(kind.to_owned()),
                    SqlValue::Text(key.to_owned()),
                ],
            )
            .unwrap()
            .first()
            .and_then(|r| r.get_i64("version"))
    }

    fn item_keys(&self) -> Vec<String> {
        self.db
            .query_rows("SELECT key FROM items ORDER BY key", &[])
            .unwrap()
            .iter()
            .map(|r| r.get_str("key").unwrap().to_owned())
            .collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db.query_rows(sql, &[]).unwrap()[0]
            .get_i64("n")
            .unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

fn attachment_fields(parent: &str, filename: &str, bytes: &[u8]) -> Value {
    json!({
        "itemType": "attachment", "parentItem": parent, "linkMode": "imported_file",
        "contentType": "text/plain", "filename": filename, "md5": md5_bytes(bytes)
    })
}

// ---------------------------------------------------------------------------------------------
// pull
// ---------------------------------------------------------------------------------------------

#[test]
fn a_first_pull_records_versions_without_conflicts_and_stores_remote_only_items() {
    let r = Rig::new("first-pull");
    r.connect();
    for k in ["ITEM0001", "ITEM0002"] {
        r.local_item(k, &format!("Title {k}"));
        r.put("item", k, json!({ "title": format!("Title {k}") }));
    }
    r.put("collection", "COLL0001", json!({ "name": "Reading" }));
    r.put("item", "REMOTE01", json!({ "title": "Only remote" }));
    r.local_item("LOCAL001", "Only local");
    assert!(
        !r.outbox_of(USER_LIBRARY).is_empty(),
        "local imports queue a push"
    );

    r.pull(&r.http);

    let st = r.status();
    assert_eq!(st.last_error, None);
    for k in ["ITEM0001", "ITEM0002", "REMOTE01"] {
        assert_eq!(
            r.version_of("item", k),
            Some(r.server_object("item", k).unwrap().0),
            "version of {k}"
        );
    }
    assert_eq!(
        r.version_of("collection", "COLL0001"),
        Some(r.server_object("collection", "COLL0001").unwrap().0)
    );
    assert_eq!(r.count("SELECT count(*) AS n FROM sync_conflicts"), 0);
    // Matching objects left the queue; the local-only item still waits to be pushed.
    assert_eq!(
        r.outbox_of(USER_LIBRARY),
        vec!["item:LOCAL001:upsert".to_owned()]
    );
    assert!(r.item_keys().contains(&"REMOTE01".to_owned()));
    assert_eq!(
        st.library_version,
        Some(r.http.state.lock().unwrap().version)
    );
}

#[test]
fn an_incremental_pull_fetches_only_what_changed_and_queues_nothing() {
    let r = Rig::new("incremental");
    r.connect();
    r.put("item", "ITEM0001", json!({ "title": "One" }));
    r.put("item", "ITEM0002", json!({ "title": "Two" }));
    let spy = Spy::new(&r.http);
    r.pull(&spy);
    let after_first = r.http.state.lock().unwrap().version;
    spy.clear();

    r.put(
        "item",
        "ITEM0001",
        json!({ "title": "One edited", "dateModified": "2026-06-02T00:00:00Z" }),
    );
    r.put("item", "ITEM0003", json!({ "title": "Three" }));
    r.pull(&spy);

    let title =
        r.db.query_rows("SELECT title FROM items WHERE key = 'ITEM0001'", &[])
            .unwrap();
    assert_eq!(title[0].get_str("title"), Some("One edited"));
    assert_eq!(r.item_keys(), ["ITEM0001", "ITEM0002", "ITEM0003"]);

    let calls = spy.calls();
    let mut fetched: Vec<String> = calls
        .iter()
        .filter(|(m, u, _)| m == "GET" && u.contains("/items?") && u.contains("itemKey="))
        .flat_map(|(_, u, _)| {
            let q = u.split_once("itemKey=").unwrap().1;
            let q = q.split('&').next().unwrap_or("");
            // The client percent-encodes the comma (like `URLSearchParams` in the TS client); the server decodes it.
            q.split("%2C").map(str::to_owned).collect::<Vec<String>>()
        })
        .collect();
    fetched.sort();
    assert_eq!(
        fetched,
        ["ITEM0001", "ITEM0003"],
        "only the changed items are fetched"
    );
    let versions_call = calls
        .iter()
        .find(|(m, u, _)| m == "GET" && u.contains("format=versions") && u.contains("/items"))
        .expect("a versions request for items");
    assert!(
        versions_call.1.contains(&format!("since={after_first}")),
        "the versions request starts at the version the first pull ended at: {}",
        versions_call.1
    );
    assert!(
        r.outbox_of(USER_LIBRARY).is_empty(),
        "pulling never queues a push"
    );
}

#[test]
fn remote_deletions_remove_items_and_collections_and_forget_their_versions() {
    let r = Rig::new("remote-delete");
    r.connect();
    r.put("collection", "COLL0001", json!({ "name": "C" }));
    r.put(
        "item",
        "ITEM0001",
        json!({ "title": "One", "collections": ["COLL0001"] }),
    );
    r.put("item", "ITEM0002", json!({ "title": "Two" }));
    r.pull(&r.http);
    assert_eq!(r.item_keys(), ["ITEM0001", "ITEM0002"]);

    r.remove_user_object("item", "ITEM0002");
    r.remove_user_object("collection", "COLL0001");
    r.pull(&r.http);

    assert_eq!(r.item_keys(), ["ITEM0001"]);
    assert_eq!(r.count("SELECT count(*) AS n FROM collections"), 0);
    assert_eq!(r.version_of("item", "ITEM0002"), None);
    assert_eq!(r.version_of("collection", "COLL0001"), None);
    assert!(r.outbox_of(USER_LIBRARY).is_empty());
}

// ---------------------------------------------------------------------------------------------
// push
// ---------------------------------------------------------------------------------------------

#[test]
fn push_is_off_by_default_and_for_read_only_keys() {
    let r = Rig::new("push-off");
    r.connect();
    r.pull(&r.http);
    r.local_item("WAIT0001", "Waiting");
    let spy = Spy::new(&r.http);

    r.push(&spy);
    assert!(
        spy.writes().is_empty(),
        "push is off by default: {:?}",
        spy.calls()
    );
    assert_eq!(r.outbox_of(USER_LIBRARY).len(), 1);

    r.http.state.lock().unwrap().can_write = false;
    r.svc.set_key(&r.db, &r.http, "k").unwrap();
    r.svc.set_options(&r.db, Some(true), None).unwrap();
    r.push(&spy);
    assert!(
        spy.writes().is_empty(),
        "a read-only key never writes: {:?}",
        spy.calls()
    );
    let err = r.status().last_error.unwrap_or_default();
    assert!(err.contains("read-only"), "{err}");
    assert_eq!(
        r.outbox_of(USER_LIBRARY).len(),
        1,
        "the queue is left alone"
    );
}

#[test]
fn trash_travels_as_deleted_1_and_a_local_erase_becomes_a_delete_request() {
    let r = Rig::new("trash-erase");
    r.connect();
    r.put("item", "ITEM0001", json!({ "title": "One" }));
    r.put("item", "ITEM0002", json!({ "title": "Two" }));
    r.pull(&r.http);
    r.svc.set_options(&r.db, Some(true), None).unwrap();

    r.db.execute(
        "UPDATE items SET deleted = 1, data = json_set(data, '$.deleted', 1) WHERE key = 'ITEM0001'",
        &[],
    )
    .unwrap();
    r.db.execute("DELETE FROM items WHERE key = 'ITEM0002'", &[])
        .unwrap();

    let spy = Spy::new(&r.http);
    r.push(&spy);

    assert_eq!(r.status().last_error, None);
    let trashed = r
        .server_object("item", "ITEM0001")
        .expect("the trashed item stays on the server");
    assert_eq!(trashed.1.get("deleted"), Some(&json!(1)));
    assert!(
        r.server_object("item", "ITEM0002").is_none(),
        "the erased item is gone"
    );
    let del = spy
        .calls()
        .into_iter()
        .find(|(m, _, _)| m == "DELETE")
        .expect("a DELETE request");
    assert!(del.1.contains("itemKey=ITEM0002"), "{}", del.1);
    assert!(
        del.2.is_some(),
        "the delete carries If-Unmodified-Since-Version"
    );
    assert_eq!(r.version_of("item", "ITEM0002"), None);
    assert!(r.outbox_of(USER_LIBRARY).is_empty());
}

// ---------------------------------------------------------------------------------------------
// groups
// ---------------------------------------------------------------------------------------------

#[test]
fn a_read_only_group_never_pushes_and_its_queued_change_is_left_alone() {
    let r = Rig::new("group-readonly");
    r.connect();
    // The user is neither owner nor admin and only admins may edit: the group is read-only.
    r.add_group(100, 7, "admins");
    r.add_group_item(100, "GRP00001", "Group item");
    r.pull(&r.http);
    let lib = r.group_lib(100);
    r.local_group_item(lib, "GRPLOCAL", "Edited here");
    r.local_item("MINE0001", "Mine");
    r.svc.set_options(&r.db, Some(true), None).unwrap();
    assert_eq!(r.outbox_of(lib).len(), 1);

    let spy = Spy::new(&r.http);
    r.push(&spy);

    let writes = spy.writes();
    assert!(
        writes.iter().all(|(u, _)| !u.contains("/groups/")),
        "nothing is written to a read-only group: {writes:?}"
    );
    assert!(r.group_object(100, "GRPLOCAL").is_none());
    assert_eq!(r.outbox_of(lib).len(), 1, "the group's queue is left alone");
    assert!(
        r.outbox_of(USER_LIBRARY).is_empty(),
        "My Library still pushes"
    );
    assert!(r.server_object("item", "MINE0001").is_some());
}

#[test]
fn a_key_that_may_not_write_never_pushes_to_a_group() {
    let r = Rig::new("group-key-readonly");
    r.http.state.lock().unwrap().can_write = false;
    r.connect();
    // The user owns the group, but the key may not write.
    r.add_group(100, 42, "members");
    r.add_group_item(100, "GRP00001", "Group item");
    r.pull(&r.http);
    let lib = r.group_lib(100);
    r.local_group_item(lib, "GRPLOCAL", "Edited here");
    r.svc.set_options(&r.db, Some(true), None).unwrap();

    let spy = Spy::new(&r.http);
    r.push(&spy);

    assert!(spy.writes().is_empty(), "{:?}", spy.calls());
    assert!(r.group_object(100, "GRPLOCAL").is_none());
    assert_eq!(r.outbox_of(lib).len(), 1);
}

#[test]
fn edits_in_a_writable_group_go_to_that_group_and_my_library_pushes_in_the_same_sync() {
    let r = Rig::new("group-push");
    r.connect();
    r.add_group(100, 42, "members");
    r.add_group_item(100, "GRP00001", "Group item");
    r.pull(&r.http);
    let lib = r.group_lib(100);
    r.local_group_item(lib, "GRPLOCAL", "Created in the group");
    r.local_item("MINE0001", "Created in My Library");
    r.svc.set_options(&r.db, Some(true), None).unwrap();
    let group_version = r.http.state.lock().unwrap().groups[&100].version;
    let user_version = r.http.state.lock().unwrap().version;

    let spy = Spy::new(&r.http);
    r.push(&spy);

    assert_eq!(r.status().last_error, None);
    let writes = spy.writes();
    let group_write = writes
        .iter()
        .find(|(u, _)| u.contains("/groups/100/items"))
        .unwrap_or_else(|| panic!("no write to the group: {writes:?}"));
    assert_eq!(
        group_write.1.as_deref(),
        Some(group_version.to_string().as_str()),
        "the group write carries the group's own library version"
    );
    let user_write = writes
        .iter()
        .find(|(u, _)| u.contains("/users/42/items"))
        .unwrap_or_else(|| panic!("no write to My Library: {writes:?}"));
    assert_eq!(
        user_write.1.as_deref(),
        Some(user_version.to_string().as_str()),
        "the My Library write carries the My Library version"
    );
    assert!(
        r.group_object(100, "GRPLOCAL").is_some(),
        "the group item reached the group"
    );
    assert!(
        r.group_object(100, "MINE0001").is_none(),
        "a My Library item never goes to the group"
    );
    assert!(r.server_object("item", "MINE0001").is_some());
    assert!(
        r.server_object("item", "GRPLOCAL").is_none(),
        "a group item never goes to My Library"
    );
    assert!(r.outbox_of(lib).is_empty());
    assert!(r.outbox_of(USER_LIBRARY).is_empty());
}

#[test]
fn remote_deletions_in_a_group_remove_only_that_groups_objects() {
    let r = Rig::new("group-delete");
    r.connect();
    r.put("item", "MINE0001", json!({ "title": "Mine" }));
    r.add_group(100, 42, "members");
    r.add_group_item(100, "GRP00001", "Group one");
    r.add_group_item(100, "GRP00002", "Group two");
    r.pull(&r.http);
    assert_eq!(r.item_keys(), ["GRP00001", "GRP00002", "MINE0001"]);

    r.remove_group_item(100, "GRP00001");
    r.pull(&r.http);

    assert_eq!(r.item_keys(), ["GRP00002", "MINE0001"]);
    assert_eq!(r.status().last_error, None);
}

#[test]
fn a_group_object_with_a_key_my_library_owns_records_no_version_and_removes_nothing_of_ours() {
    let r = Rig::new("group-key-collision");
    r.connect();
    let mine = r.put("item", "SAME0001", json!({ "title": "Mine" }));
    r.add_group(100, 42, "members");
    r.add_group_item(100, "SAME0001", "Group copy");
    r.pull(&r.http);

    let title =
        r.db.query_rows(
            "SELECT title, library_id FROM items WHERE key = 'SAME0001'",
            &[],
        )
        .unwrap();
    assert_eq!(title[0].get_str("title"), Some("Mine"));
    assert_eq!(title[0].get_i64("library_id"), Some(USER_LIBRARY));
    assert_eq!(
        r.version_of("item", "SAME0001"),
        Some(mine),
        "the recorded version is My Library's, not the group's"
    );

    // The group erases its object with that key: ours stays.
    r.remove_group_item(100, "SAME0001");
    r.pull(&r.http);
    let after =
        r.db.query_rows("SELECT title FROM items WHERE key = 'SAME0001'", &[])
            .unwrap();
    assert_eq!(after.len(), 1, "the group's deletion removed our item");
    assert_eq!(after[0].get_str("title"), Some("Mine"));
}

// ---------------------------------------------------------------------------------------------
// account
// ---------------------------------------------------------------------------------------------

#[test]
fn the_same_account_can_set_its_key_again_but_another_account_cannot() {
    let r = Rig::new("same-account");
    r.connect();
    let st = r.svc.set_key(&r.db, &r.http, "k2").unwrap();
    assert!(st.account.key_set);
    assert_eq!(st.account.user_id, Some(42));

    r.http.state.lock().unwrap().user_id = 99;
    let err = r.svc.set_key(&r.db, &r.http, "k3").unwrap_err();
    assert!(
        matches!(err, CoreError::Http { status: 409, .. }),
        "{err:?}"
    );
    // After a reset the other account is welcome.
    r.svc.reset_account(&r.db).unwrap();
    let st = r.svc.set_key(&r.db, &r.http, "k3").unwrap();
    assert_eq!(st.account.user_id, Some(99));
}

// ---------------------------------------------------------------------------------------------
// files
// ---------------------------------------------------------------------------------------------

#[test]
fn files_off_never_touches_a_file_endpoint_during_a_sync() {
    let r = Rig::new("files-off");
    r.connect();
    r.put("item", "PARENT01", json!({ "title": "P" }));
    r.put(
        "item",
        "ATT00001",
        attachment_fields("PARENT01", "one.txt", b"bytes"),
    );
    r.http
        .state
        .lock()
        .unwrap()
        .files
        .insert("ATT00001".into(), b"bytes".to_vec());
    r.svc
        .set_options(&r.db, Some(true), Some(FilesMode::Off))
        .unwrap();
    r.local_item("LOCAL001", "x");

    let spy = Spy::new(&r.http);
    let st = r.sync_now(&spy);

    let touched: Vec<String> = spy
        .calls()
        .into_iter()
        .map(|(_, u, _)| u)
        .filter(|u| u.ends_with("/file") || u.contains("/blob/") || u.contains("/upload/"))
        .collect();
    assert!(touched.is_empty(), "file endpoints were used: {touched:?}");
    assert!(st.file_job.is_none());
    assert!(
        !r.tmp.join("storage").exists(),
        "no storage folder was created"
    );
}

#[test]
fn download_missing_writes_into_storage_rejects_a_wrong_md5_and_a_second_run_is_smaller() {
    let r = Rig::new("download-missing");
    r.connect();
    r.put("item", "PARENT01", json!({ "title": "P" }));
    r.put(
        "item",
        "ATT00001",
        attachment_fields("PARENT01", "one.txt", b"good bytes"),
    );
    // The item says one md5, the file on the server holds other bytes.
    r.put(
        "item",
        "ATT00002",
        attachment_fields("PARENT01", "two.txt", b"what the item promises"),
    );
    {
        let mut st = r.http.state.lock().unwrap();
        st.files.insert("ATT00001".into(), b"good bytes".to_vec());
        st.files.insert("ATT00002".into(), b"tampered".to_vec());
    }
    r.pull(&r.http);
    r.svc
        .set_options(&r.db, None, Some(FilesMode::Download))
        .unwrap();

    let st = r.svc.download_missing(&r.db, &NativeFs, &r.http).unwrap();

    let job = st.file_job.expect("a file job ran");
    assert_eq!((job.total, job.done, job.failed), (2, 1, 1), "{job:?}");
    assert_eq!(
        std::fs::read(r.tmp.join("storage/ATT00001/one.txt")).unwrap(),
        b"good bytes"
    );
    assert!(
        !r.tmp.join("storage/ATT00002/two.txt").exists(),
        "a file whose md5 does not match was kept"
    );
    assert!(!r.tmp.join("storage/ATT00002/two.txt.part").exists());
    assert_eq!(
        r.count("SELECT count(*) AS n FROM sync_outbox"),
        0,
        "downloading queues nothing"
    );

    let again = r.svc.download_missing(&r.db, &NativeFs, &r.http).unwrap();
    let job2 = again.file_job.expect("a second file job ran");
    assert_eq!(
        job2.total, 1,
        "only the file that is still missing is tried again: {job2:?}"
    );
}

/// A synced attachment: both sides hold `v1`, the file base is recorded.
fn synced_attachment(r: &Rig, v1: &[u8]) {
    synced_attachment_named(r, "one.txt", v1);
}

fn synced_attachment_named(r: &Rig, name: &str, v1: &[u8]) {
    std::fs::create_dir_all(r.tmp.join("storage/ATT00001")).unwrap();
    r.put("item", "PARENT01", json!({ "title": "P" }));
    r.put(
        "item",
        "ATT00001",
        attachment_fields("PARENT01", name, v1),
    );
    {
        let mut st = r.http.state.lock().unwrap();
        st.files.insert("ATT00001".into(), v1.to_vec());
    }
    std::fs::write(r.tmp.join("storage/ATT00001").join(name), v1).unwrap();
    r.connect();
    r.svc
        .set_options(&r.db, None, Some(FilesMode::Sync))
        .unwrap();
    r.sync_now(&r.http);
    assert_eq!(r.status().conflicts, 0);
}

#[test]
fn a_server_replacement_reaches_an_unchanged_local_copy() {
    let r = Rig::new("server-replaces");
    synced_attachment(&r, b"v1");

    let v2 = b"version two from the server";
    r.put(
        "item",
        "ATT00001",
        attachment_fields("PARENT01", "one.txt", v2),
    );
    r.http
        .state
        .lock()
        .unwrap()
        .files
        .insert("ATT00001".into(), v2.to_vec());
    r.sync_now(&r.http);

    assert_eq!(
        std::fs::read(r.tmp.join("storage/ATT00001/one.txt")).unwrap(),
        v2,
        "the server's new file did not reach the unchanged local copy"
    );
    assert_eq!(r.status().conflicts, 0);
    let copies = std::fs::read_dir(r.tmp.join("storage/ATT00001"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".conflict-"))
        .count();
    assert_eq!(copies, 0);
}

#[test]
fn a_damaged_pdf_on_the_server_does_not_replace_a_good_one() {
    let r = Rig::new("damaged-pdf");
    let good = b"%PDF-1.7\ngood\nstartxref\n0\n%%EOF\n";
    synced_attachment_named(&r, "one.pdf", good);
    let on_server = |bytes: &[u8]| {
        r.put("item", "ATT00001", attachment_fields("PARENT01", "one.pdf", bytes));
        r.http.state.lock().unwrap().files.insert("ATT00001".into(), bytes.to_vec());
    };
    let here = || std::fs::read(r.tmp.join("storage/ATT00001/one.pdf")).unwrap();

    on_server(b"%PDF-1.7\ncut o");
    let spy = Spy::new(&r.http);
    r.sync_now(&spy);
    r.sync_now(&spy);
    assert_eq!(here(), good);
    assert_eq!(r.status().conflicts, 1, "the person is told once");
    let fetched = spy.calls().iter().filter(|(m, u, _)| m == "GET" && u.ends_with("/items/ATT00001/file")).count();
    assert_eq!(fetched, 1, "and it is not fetched at every sync");

    let repaired = b"%PDF-1.7\nrepaired\nstartxref\n0\n%%EOF\n";
    on_server(repaired);
    r.sync_now(&spy);
    assert_eq!(here(), repaired);
}

#[test]
fn a_local_edit_is_uploaded_when_the_servers_file_is_unchanged() {
    let r = Rig::new("local-uploads");
    synced_attachment(&r, b"v1");

    let edited = b"edited here, longer than before";
    std::fs::write(r.tmp.join("storage/ATT00001/one.txt"), edited).unwrap();
    r.sync_now(&r.http);

    assert_eq!(
        r.http.state.lock().unwrap().files.get("ATT00001").cloned(),
        Some(edited.to_vec()),
        "the local edit did not reach the server"
    );
    assert_eq!(r.status().conflicts, 0);
    assert_eq!(
        std::fs::read(r.tmp.join("storage/ATT00001/one.txt")).unwrap(),
        edited
    );
}

#[test]
fn a_local_file_the_server_lacks_is_uploaded_once() {
    let r = Rig::new("upload-once");
    std::fs::create_dir_all(r.tmp.join("storage/ATT00001")).unwrap();
    r.put("item", "PARENT01", json!({ "title": "P" }));
    // The server knows the attachment but holds no file for it (no md5).
    r.put(
        "item",
        "ATT00001",
        json!({
            "itemType": "attachment", "parentItem": "PARENT01", "linkMode": "imported_file",
            "contentType": "text/plain", "filename": "one.txt"
        }),
    );
    std::fs::write(r.tmp.join("storage/ATT00001/one.txt"), b"fresh local bytes").unwrap();
    r.connect();
    r.svc
        .set_options(&r.db, None, Some(FilesMode::Sync))
        .unwrap();

    let spy = Spy::new(&r.http);
    r.sync_now(&spy);
    let file_posts = |spy: &Spy<'_>| {
        spy.calls()
            .iter()
            .filter(|(m, u, _)| m == "POST" && u.ends_with("/items/ATT00001/file"))
            .count()
    };
    assert_eq!(
        r.http.state.lock().unwrap().files.get("ATT00001").cloned(),
        Some(b"fresh local bytes".to_vec()),
        "the file was not uploaded"
    );
    let first = file_posts(&spy);
    assert_eq!(first, 2, "one authorisation and one registration");

    r.sync_now(&spy);
    assert_eq!(file_posts(&spy), first, "the file was uploaded again");
}

// ---------------------------------------------------------------------------------------------
// annotations
// ---------------------------------------------------------------------------------------------

impl Rig {
    /// A library that has received a PDF and highlights from zotero.org.
    fn with_highlights(name: &str, highlights: &[(&str, Value)]) -> Self {
        let r = Self::new(name);
        r.connect();
        r.put("item", "PDFATT01", json!({ "itemType": "attachment", "linkMode": "imported_url", "contentType": "application/pdf" }));
        for (key, tags) in highlights {
            r.put("item", key, json!({
                "itemType": "annotation", "parentItem": "PDFATT01", "annotationType": "highlight",
                "annotationText": "quoted", "annotationComment": "", "annotationColor": "#ffd400",
                "annotationPageLabel": "1", "annotationSortIndex": "00000|000412|00172", "annotationAuthorName": "",
                "annotationPosition": "{\"pageIndex\":0,\"rects\":[[72,604.123,301.457,616.891]]}", "tags": tags
            }));
        }
        r.pull(&r.http);
        r.svc.set_options(&r.db, Some(true), None).unwrap();
        assert_eq!(r.status().last_error, None);
        r
    }

    fn annotation(&self, key: &str) -> Value {
        let rows = self.db.query_rows("SELECT data FROM annotations WHERE key = ?", &[SqlValue::Text(key.to_owned())]);
        serde_json::from_str(rows.unwrap()[0].get_str("data").unwrap()).unwrap()
    }

    fn set_annotation(&self, key: &str, path: &str, value: Value) {
        self.db
            .execute(
                "UPDATE annotations SET data = json_set(data, ?, json(?)) WHERE key = ?",
                &[SqlValue::Text(path.to_owned()), SqlValue::Text(value.to_string()), SqlValue::Text(key.to_owned())],
            )
            .unwrap();
    }

    fn server_tags(&self, key: &str) -> Value {
        self.server_object("item", key).unwrap().1["tags"].clone()
    }
}

#[test]
fn the_tags_of_an_annotation_have_one_form_here_and_another_on_zotero_org() {
    let r = Rig::with_highlights("ann-forms", &[("MARK0001", json!([{ "tag": "auto", "type": 1 }, { "tag": "mine" }]))]);
    assert_eq!(r.annotation("MARK0001")["tags"], json!([{ "name": "auto", "type": 1 }, { "name": "mine" }]));

    r.set_annotation("MARK0001", "$.tags", json!([{ "name": "auto", "type": 1 }, { "name": "new" }]));
    r.push(&r.http);
    assert_eq!(r.status().last_error, None);
    assert_eq!(r.server_tags("MARK0001"), json!([{ "tag": "auto", "type": 1 }, { "tag": "new" }]));
}

/// Only the edited one of many that an older version stored is sent.
#[test]
fn tags_in_the_old_form_are_no_change() {
    let keys: Vec<String> = (0..60).map(|i| format!("MARK00{i:02}")).collect();
    let tags = json!([{ "tag": "auto", "type": 1 }, { "tag": "mine" }]);
    let all: Vec<(&str, Value)> = keys.iter().map(|key| (key.as_str(), tags.clone())).collect();
    let r = Rig::with_highlights("ann-old", &all);
    r.db.execute_batch("INSERT INTO sync_flags(name) VALUES('suppress')").unwrap();
    for key in &keys {
        r.set_annotation(key, "$.tags", tags.clone());
    }
    r.db.execute_batch("DELETE FROM sync_flags").unwrap();

    let spy = Spy::new(&r.http);
    r.sync_now(&spy);
    assert!(spy.writes().is_empty());

    // An edit of every one that leaves the tags alone but writes them in the new form.
    for key in &keys {
        r.set_annotation(key, "$.tags", json!([{ "name": "mine" }, { "name": "auto", "type": 1 }]));
    }
    r.sync_now(&spy);
    assert_eq!(r.status().last_error, None);
    assert!(spy.writes().is_empty(), "the same tags in another form");
    assert!(r.outbox_of(USER_LIBRARY).is_empty());
}

#[test]
fn a_tag_given_elsewhere_joins_one_given_here() {
    let r = Rig::with_highlights("ann-both", &[("MARK0001", json!([{ "tag": "first" }]))]);
    r.set_annotation("MARK0001", "$.tags", json!([{ "name": "first" }, { "name": "here" }]));
    let mut there = r.server_object("item", "MARK0001").unwrap().1;
    there.insert("tags".into(), json!([{ "tag": "first" }, { "tag": "there", "type": 1 }]));
    r.put("item", "MARK0001", Value::Object(there));
    r.sync_now(&r.http);
    assert_eq!(r.status().last_error, None);
    let names = |tags: &Value, field: &str| -> HashSet<String> {
        tags.as_array().unwrap().iter().map(|tag| tag[field].as_str().unwrap().to_owned()).collect()
    };
    let all: HashSet<String> = ["first", "here", "there"].map(str::to_owned).into();
    assert_eq!(names(&r.server_tags("MARK0001"), "tag"), all);
    assert_eq!(names(&r.annotation("MARK0001")["tags"], "name"), all);
}

#[test]
fn annotations_of_the_pdf_are_not_for_zotero_org() {
    let r = Rig::with_highlights("ann-external", &[]);
    let mark = json!({
        "id": "MARK0001", "type": "highlight", "color": "#ffd400", "sortIndex": "00000|000001|00001",
        "position": { "pageIndex": 0, "rects": [[1, 2, 3, 4]] }, "tags": [], "isExternal": true
    });
    zn_db::db::annotations::upsert_annotations(&r.db, "PDFATT01", &[mark]).unwrap();
    r.sync_now(&r.http);
    assert_eq!(r.status().last_error, None);
    assert!(r.server_object("item", "MARK0001").is_none());
    assert!(r.outbox_of(USER_LIBRARY).is_empty(), "and nothing waits");
    assert_eq!(r.annotation("MARK0001")["isExternal"], true);
}

impl Rig {
    /// Stores the tags of an annotation as an older version did, without telling anyone.
    fn old_tags(&self, key: &str, tags: Value) {
        self.db.execute_batch("INSERT INTO sync_flags(name) VALUES('suppress')").unwrap();
        self.set_annotation(key, "$.tags", tags);
        self.db.execute_batch("DELETE FROM sync_flags").unwrap();
    }

    /// The first start after an update from an older version.
    fn update_zinc(&self) {
        self.db.execute_batch("DELETE FROM meta WHERE name = 'annotation_tags_mended'").unwrap();
        self.start_zinc();
    }

    fn start_zinc(&self) {
        zn_db::migrations::migrate(&self.db, ":memory:", Default::default()).unwrap();
    }
}

#[test]
fn tags_that_an_older_version_dropped_come_back_while_the_edit_is_not_sent() {
    let tags = json!([{ "tag": "auto", "type": 1 }, { "tag": "mine" }]);
    let r = Rig::with_highlights("ann-dropped", &[("MARK0001", tags.clone())]);
    r.old_tags("MARK0001", tags.clone());
    // What the old reader wrote for a new comment and a new tag.
    r.set_annotation("MARK0001", "$.comment", json!("note"));
    r.set_annotation("MARK0001", "$.tags", json!([{ "name": "new" }]));

    r.update_zinc();
    r.sync_now(&r.http);

    assert_eq!(r.status().last_error, None);
    let all = json!([{ "tag": "auto", "type": 1 }, { "tag": "mine" }, { "tag": "new" }]);
    let mut there = r.server_tags("MARK0001");
    there.as_array_mut().unwrap().sort_by_key(|tag| tag["tag"].to_string());
    assert_eq!(there, all);

    // Once mended, a tag that is taken away stays away.
    r.set_annotation("MARK0001", "$.tags", json!([{ "name": "mine" }]));
    r.start_zinc();
    r.sync_now(&r.http);
    assert_eq!(r.server_tags("MARK0001"), json!([{ "tag": "mine" }]));
}

#[test]
fn a_tag_that_an_older_version_never_sent_is_sent_and_others_are_not() {
    let keys = ["MARK0001", "MARK0002", "MARK0003"];
    let r = Rig::with_highlights("ann-unsent", &keys.map(|key| (key, json!([]))));
    r.old_tags("MARK0001", json!([{ "name": "given here" }]));
    // From Zotero on this computer, which sends its tags itself.
    r.old_tags("MARK0002", json!([{ "name": "from Zotero" }]));
    r.db.execute_batch(
        "INSERT INTO sync_flags(name) VALUES('suppress');
         UPDATE annotations SET data = json_remove(data, '$.version') WHERE key = 'MARK0002';
         DELETE FROM sync_flags;",
    )
    .unwrap();

    r.update_zinc();
    assert_eq!(r.outbox_of(USER_LIBRARY), ["annotation:MARK0001:upsert"]);
    r.sync_now(&r.http);

    assert_eq!(r.status().last_error, None);
    assert_eq!(r.server_tags("MARK0001"), json!([{ "tag": "given here" }]));
    assert!(r.outbox_of(USER_LIBRARY).is_empty());
}
