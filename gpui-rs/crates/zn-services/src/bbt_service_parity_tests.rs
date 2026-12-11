//! Port of `core/test/bbt/autoexport.test.ts` and of the pin, unpin, stale-count, preview, backfill and settings parts of
//! `core/test/bbt/keys.test.ts` onto `bbt_service.rs`.
//!
//! The TS auto-export scheduler polls and sleeps; the Rust one is driven by [`AutoExportScheduler::tick`] with a clock
//! the test passes in, so the debounce and idle tests below need no sleeping.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use zn_db::db::collections::{add_items_to_collection, create_collection, CreateCollectionOptions};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_db::db::rusqlite_backend::RusqliteBackend;

// ---------------------------------------------------------------- helpers

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-bbt-autoexport-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self, parts: &[&str]) -> String {
        let mut p = self.0.clone();
        for part in parts {
            p.push(part);
        }
        p.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn library() -> RusqliteBackend {
    RusqliteBackend::open_library(":memory:").expect("in-memory library")
}

fn paper(title: &str) -> Value {
    json!({
        "itemType": "journalArticle",
        "title": title,
        "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
        "date": "2020"
    })
}

fn add(db: &dyn SqlBackend, data: Value) -> String {
    let detail = create_item(
        db,
        data.as_object().expect("item data is an object"),
        None,
        CreateItemOptions::default(),
    )
    .expect("create item");
    detail
        .data
        .get("key")
        .and_then(Value::as_str)
        .expect("created item key")
        .to_owned()
}

fn patch(db: &dyn SqlBackend, key: &str, changes: Value) {
    patch_item(db, key, changes.as_object().expect("changes are an object")).expect("patch item");
}

fn stored(db: &dyn SqlBackend, key: &str) -> Value {
    let rows = db
        .query_rows(
            "SELECT data FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .expect("read item");
    serde_json::from_str(rows[0].get_str("data").expect("item data")).expect("item JSON")
}

fn settings(db: &dyn SqlBackend, patch: Value) -> BbtSettings {
    set_bbt_settings(db, patch.as_object().expect("settings patch is an object"))
        .expect("store settings")
}

/// What the TS tests do in `beforeEach`: short debounce and idle delays.
fn quick_delays(db: &dyn SqlBackend) {
    settings(
        db,
        json!({ "autoExportDelay": 0.05, "autoExportIdle": 0.15 }),
    );
}

fn new_export(path: &str, format: &str) -> NewAutoExport {
    NewAutoExport {
        path: path.to_owned(),
        format: format.to_owned(),
        collection_key: None,
        trigger: None,
        options: AutoExportOptions::default(),
    }
}

fn rejected<T>(result: CoreResult<T>) -> (u16, String) {
    match result {
        Err(CoreError::Http {
            status, message, ..
        }) => (status, message),
        Err(other) => panic!("expected an HTTP error, got {}", other),
        Ok(_) => panic!("expected an error"),
    }
}

fn no_base_dir() -> Option<String> {
    None
}

fn read(path: &str) -> String {
    fs::read_to_string(path).expect("read export file")
}

fn key_is(db: &dyn SqlBackend, item: &str, key: &str, pinned: bool) {
    assert_eq!(
        key_info(db, item).expect("key info"),
        Some(KeyInfo {
            key: key.to_owned(),
            pinned
        })
    );
}

// ---------------------------------------------------------------- adding and running

#[test]
fn adding_an_auto_export_writes_the_file_straight_away() {
    let dir = TempDir::new();
    let db = library();
    quick_delays(&db);
    add(&db, paper("Alpha beta gamma"));

    let ae = add_auto_export(
        &db,
        new_export(&dir.path(&["out", "lib.bib"]), "betterbiblatex"),
        None,
    )
    .expect("add auto-export");

    assert_eq!(ae.status, AutoExportStatus::Done);
    assert_eq!(ae.count, Some(1));
    assert_eq!(ae.scope_name, "My Library");
    assert_eq!(ae.scope.scope_type, "library");
    assert!(ae.last_export.is_some());
    assert!(ae.error.is_none());
    assert!(read(&ae.path).contains("@article{smithAlphaBetaGamma2020,"));
}

#[test]
fn adding_an_auto_export_validates_format_absolute_path_and_collection() {
    let dir = TempDir::new();
    let db = library();
    let path = dir.path(&["a.bib"]);

    let (status, message) = rejected(add_auto_export(&db, new_export(&path, "ris"), None));
    assert_eq!(status, 400);
    assert!(message.contains("format"), "{message}");

    let (status, message) = rejected(add_auto_export(
        &db,
        new_export("relative.bib", "betterbibtex"),
        None,
    ));
    assert_eq!(status, 400);
    assert!(message.contains("absolute"), "{message}");

    let mut unknown_collection = new_export(&path, "betterbibtex");
    unknown_collection.collection_key = Some("NOPE0000".to_owned());
    let (status, message) = rejected(add_auto_export(&db, unknown_collection, None));
    assert_eq!(status, 404);
    assert!(message.contains("collection"), "{message}");

    assert!(
        list_auto_exports(&db).expect("list").is_empty(),
        "nothing was stored"
    );
    assert!(!std::path::Path::new(&path).exists(), "nothing was written");
}

#[test]
fn a_collection_scope_only_writes_that_collection_and_its_sub_collections() {
    let dir = TempDir::new();
    let db = library();
    let in_root = add(&db, paper("In collection"));
    let in_sub = add(&db, paper("In sub-collection"));
    add(&db, paper("Outside"));
    let root = create_collection(
        &db,
        "Thesis",
        None,
        None,
        CreateCollectionOptions::default(),
    )
    .expect("create collection");
    let sub = create_collection(
        &db,
        "Chapter",
        Some(&root.key),
        None,
        CreateCollectionOptions::default(),
    )
    .expect("create sub-collection");
    add_items_to_collection(&db, &root.key, &[in_root.clone()]).expect("fill collection");
    add_items_to_collection(&db, &sub.key, &[in_sub.clone()]).expect("fill sub-collection");

    let mut whole = new_export(&dir.path(&["c.json"]), "bettercsljson");
    whole.collection_key = Some(root.key.clone());
    let ae = add_auto_export(&db, whole, None).expect("add auto-export");
    assert_eq!(ae.scope_name, "Thesis");
    assert_eq!(ae.scope.scope_type, "collection");
    assert_eq!(ae.scope.key.as_deref(), Some(root.key.as_str()));
    assert_eq!(ae.count, Some(2));
    let parsed: Value = serde_json::from_str(&read(&ae.path)).expect("Better CSL JSON");
    assert_eq!(
        parsed.as_array().map(Vec::len),
        Some(2),
        "the collection and its sub-collection"
    );

    let mut only_sub = new_export(&dir.path(&["s.json"]), "bettercsljson");
    only_sub.collection_key = Some(sub.key.clone());
    let ae = add_auto_export(&db, only_sub, None).expect("add auto-export");
    assert_eq!(ae.scope_name, "Chapter");
    let parsed: Value = serde_json::from_str(&read(&ae.path)).expect("Better CSL JSON");
    assert_eq!(parsed.as_array().map(Vec::len), Some(1));
}

#[test]
fn list_export_now_and_remove() {
    let dir = TempDir::new();
    let db = library();
    let ae = add_auto_export(&db, new_export(&dir.path(&["x.bib"]), "betterbibtex"), None)
        .expect("add auto-export");
    assert_eq!(
        list_auto_exports(&db)
            .expect("list")
            .iter()
            .map(|e| e.id)
            .collect::<Vec<_>>(),
        vec![ae.id]
    );

    fs::remove_file(&ae.path).expect("delete the export file");
    let again = run_auto_export(&db, ae.id, None).expect("export now");
    assert_eq!(again.status, AutoExportStatus::Done);
    assert!(
        std::path::Path::new(&ae.path).exists(),
        "a missing file is written again"
    );

    assert!(remove_auto_export(&db, ae.id).expect("remove"));
    assert!(list_auto_exports(&db).expect("list").is_empty());
    assert!(!remove_auto_export(&db, ae.id).expect("remove again"));
    assert!(
        std::path::Path::new(&ae.path).exists(),
        "the file it wrote stays"
    );
}

#[test]
fn a_write_failure_is_reported_in_the_status_not_thrown() {
    let dir = TempDir::new();
    let db = library();
    let blocker = dir.path(&["blocker"]);
    fs::write(&blocker, "x").expect("write blocker file");

    let ae = add_auto_export(
        &db,
        new_export(&dir.path(&["blocker", "sub", "lib.bib"]), "betterbibtex"),
        None,
    )
    .expect("a write failure is recorded on the export, not returned as an error");
    assert_eq!(ae.status, AutoExportStatus::Error);
    assert!(ae.error.as_deref().is_some_and(|e| !e.is_empty()));
    assert_eq!(
        list_auto_exports(&db).expect("list")[0].status,
        AutoExportStatus::Error
    );
}

#[test]
fn writes_are_atomic_no_temp_files_are_left_and_an_unchanged_export_does_not_touch_the_file() {
    let dir = TempDir::new();
    let db = library();
    add(&db, paper("Alpha"));
    let ae = add_auto_export(
        &db,
        new_export(&dir.path(&["lib.bib"]), "betterbiblatex"),
        None,
    )
    .expect("add auto-export");

    let leftovers: Vec<String> = fs::read_dir(&dir.0)
        .expect("read folder")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".bbt-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    fs::OpenOptions::new()
        .write(true)
        .open(&ae.path)
        .and_then(|f| f.set_modified(past))
        .expect("set past mtime");
    let before = fs::metadata(&ae.path)
        .and_then(|m| m.modified())
        .expect("mtime");
    let again = run_auto_export(&db, ae.id, None).expect("export now");
    assert_eq!(again.status, AutoExportStatus::Done);
    let after = fs::metadata(&ae.path)
        .and_then(|m| m.modified())
        .expect("mtime");
    assert_eq!(
        before, after,
        "the text did not change, so the file is left alone"
    );
}

// ---------------------------------------------------------------- rewrite on change (driven by a test clock)

#[test]
fn the_file_is_rewritten_once_after_a_burst_of_edits_pending_then_done() {
    let dir = TempDir::new();
    let db = library();
    quick_delays(&db);
    let a = add(&db, paper("Alpha"));
    let ae = add_auto_export(
        &db,
        new_export(&dir.path(&["lib.bib"]), "betterbiblatex"),
        None,
    )
    .expect("add auto-export");
    let mut sched = AutoExportScheduler::new();
    sched.note_ran(&db, ae.id);
    let mut runs = 0usize;

    let t0 = 10_000u64;
    runs += sched.tick(&db, t0, &no_base_dir, 4).len();
    assert_eq!(runs, 0, "nothing changed yet");

    // Three quick edits...
    patch(&db, &a, json!({ "title": "Bravo" }));
    patch(&db, &a, json!({ "title": "Charlie" }));
    patch(&db, &a, json!({ "title": "Delta" }));
    runs += sched.tick(&db, t0 + 10, &no_base_dir, 4).len();
    assert_eq!(runs, 0, "waiting for the quiet period");
    assert!(read(&ae.path).contains("Alpha"), "not rewritten yet");
    assert_eq!(
        list_auto_exports(&db).expect("list")[0].status,
        AutoExportStatus::Pending
    );

    // ...and a later edit pushes the rewrite further out.
    patch(&db, &a, json!({ "title": "Echo" }));
    runs += sched.tick(&db, t0 + 40, &no_base_dir, 4).len();
    runs += sched.tick(&db, t0 + 70, &no_base_dir, 4).len();
    assert_eq!(runs, 0, "each new change moves the due time out");
    assert!(read(&ae.path).contains("Alpha"));

    let ran = sched.tick(&db, t0 + 100, &no_base_dir, 4);
    runs += ran.len();
    assert_eq!(runs, 1, "the burst gives one rewrite, not four");
    assert_eq!(ran[0].status, AutoExportStatus::Done);
    let text = read(&ae.path);
    assert!(text.contains("title = {Echo}"), "{text}");
    assert!(text.contains("@article{smithEcho2020,"), "{text}");

    runs += sched.tick(&db, t0 + 300, &no_base_dir, 4).len();
    assert_eq!(runs, 1, "nothing is left to do");
    assert_eq!(
        list_auto_exports(&db).expect("list")[0].status,
        AutoExportStatus::Done
    );
}

#[test]
fn adding_an_item_adding_it_to_a_collection_and_trashing_it_all_trigger_a_rewrite() {
    let dir = TempDir::new();
    let db = library();
    quick_delays(&db);
    let coll = create_collection(&db, "Coll", None, None, CreateCollectionOptions::default())
        .expect("create collection");
    let mut new = new_export(&dir.path(&["c.bib"]), "betterbibtex");
    new.collection_key = Some(coll.key.clone());
    let ae = add_auto_export(&db, new, None).expect("add auto-export");
    assert_eq!(
        read(&ae.path),
        "",
        "an empty collection gives an empty file"
    );

    let mut sched = AutoExportScheduler::new();
    sched.note_ran(&db, ae.id);
    assert!(sched.tick(&db, 1_000, &no_base_dir, 4).is_empty());

    let a = add(&db, paper("Alpha"));
    add_items_to_collection(&db, &coll.key, &[a.clone()]).expect("add to collection");
    assert!(
        sched.tick(&db, 1_010, &no_base_dir, 4).is_empty(),
        "debounced"
    );
    assert_eq!(sched.tick(&db, 1_100, &no_base_dir, 4).len(), 1);
    assert!(read(&ae.path).contains("@article{smithAlpha2020,"));

    patch(&db, &a, json!({ "deleted": 1 }));
    assert!(sched.tick(&db, 2_000, &no_base_dir, 4).is_empty());
    assert_eq!(sched.tick(&db, 2_100, &no_base_dir, 4).len(), 1);
    assert_eq!(read(&ae.path), "", "a trashed item leaves the export");
}

#[test]
fn an_idle_export_waits_for_the_longer_quiet_period() {
    let dir = TempDir::new();
    let db = library();
    quick_delays(&db);
    let a = add(&db, paper("Alpha"));
    let mut new = new_export(&dir.path(&["idle.bib"]), "betterbibtex");
    new.trigger = Some("idle".to_owned());
    let ae = add_auto_export(&db, new, None).expect("add auto-export");
    assert_eq!(ae.trigger, "idle");

    let mut sched = AutoExportScheduler::new();
    sched.note_ran(&db, ae.id);
    assert!(sched.tick(&db, 20_000, &no_base_dir, 4).is_empty());

    patch(&db, &a, json!({ "title": "Bravo" }));
    assert!(sched.tick(&db, 20_005, &no_base_dir, 4).is_empty());
    // Longer than the change delay (50 ms) but shorter than the idle delay (150 ms).
    assert!(sched.tick(&db, 20_100, &no_base_dir, 4).is_empty());
    assert!(read(&ae.path).contains("Alpha"));

    assert_eq!(sched.tick(&db, 20_170, &no_base_dir, 4).len(), 1);
    assert!(read(&ae.path).contains("Bravo"));
}

#[test]
fn changes_made_by_raw_sql_are_noticed_too() {
    let dir = TempDir::new();
    let db = library();
    quick_delays(&db);
    let a = add(&db, paper("Alpha"));
    let ae = add_auto_export(&db, new_export(&dir.path(&["s.bib"]), "betterbibtex"), None)
        .expect("add auto-export");
    let mut sched = AutoExportScheduler::new();
    sched.note_ran(&db, ae.id);
    assert!(sched.tick(&db, 5_000, &no_base_dir, 4).is_empty());

    db.execute(
        "UPDATE items SET data = json_set(data, '$.title', 'Synced title') WHERE key = ?",
        &[SqlValue::Text(a)],
    )
    .expect("raw update, as the Zotero sync writes");
    assert!(sched.tick(&db, 5_010, &no_base_dir, 4).is_empty());
    assert_eq!(sched.tick(&db, 5_100, &no_base_dir, 4).len(), 1);
    assert!(read(&ae.path).contains("Synced"));
}

#[test]
fn an_export_the_scheduler_has_not_seen_runs_on_its_first_tick() {
    let dir = TempDir::new();
    let db = library();
    add(&db, paper("Alpha"));
    let ae = add_auto_export(
        &db,
        new_export(&dir.path(&["new.bib"]), "betterbibtex"),
        None,
    )
    .expect("add auto-export");

    let mut sched = AutoExportScheduler::new();
    let ran = sched.tick(&db, 100, &no_base_dir, 4);
    assert_eq!(ran.len(), 1);
    assert_eq!(ran[0].id, ae.id);
    assert_eq!(ran[0].status, AutoExportStatus::Done);
}

// ---------------------------------------------------------------- keys: pin, unpin, preview, stale, backfill, settings

#[test]
fn pin_stores_the_key_in_the_citation_key_field_and_keeps_it_when_the_item_changes() {
    let db = library();
    let a = add(&db, paper("Deep learning for radiology"));

    let pinned = pin_key(&db, &a, None).expect("pin");
    assert_eq!(
        pinned,
        KeyInfo {
            key: "smithDeepLearningRadiology2020".to_owned(),
            pinned: true
        }
    );
    assert_eq!(
        stored(&db, &a)["citationKey"],
        "smithDeepLearningRadiology2020"
    );

    patch(&db, &a, json!({ "title": "A completely different title" }));
    key_is(&db, &a, "smithDeepLearningRadiology2020", true);
}

#[test]
fn pin_with_an_explicit_key_cleans_the_extra_lines_and_rejects_invalid_keys() {
    let db = library();
    let mut data = paper("Deep learning for radiology");
    data["extra"] = json!("Citation Key: old\nkeep: me");
    let a = add(&db, data);

    let pinned = pin_key(&db, &a, Some("custom2020")).expect("pin");
    assert_eq!(
        pinned,
        KeyInfo {
            key: "custom2020".to_owned(),
            pinned: true
        }
    );
    let item = stored(&db, &a);
    assert_eq!(item["extra"], "keep: me", "the field is the single source");
    assert_eq!(item["citationKey"], "custom2020");

    let (status, _) = rejected(pin_key(&db, &a, Some("bad key{")));
    assert_eq!(status, 400);
    key_is(&db, &a, "custom2020", true);
}

#[test]
fn unpin_removes_the_pin_and_generates_a_fresh_key() {
    let db = library();
    let mut data = paper("Deep learning for radiology");
    data["citationKey"] = json!("pinned1");
    let a = add(&db, data);
    key_is(&db, &a, "pinned1", true);

    let fresh = unpin_key(&db, &a).expect("unpin");
    assert_eq!(
        fresh,
        KeyInfo {
            key: "smithDeepLearningRadiology2020".to_owned(),
            pinned: false
        }
    );
    assert_eq!(stored(&db, &a)["citationKey"].as_str().unwrap_or(""), "");
}

#[test]
fn formula_validation_and_preview() {
    let db = library();
    let a = add(&db, paper("Deep learning for radiology"));

    let ok = preview_formula(&db, "auth.lower + year", None).expect("preview");
    assert!(ok.ok && ok.error.is_none());
    assert_eq!(ok.preview.as_deref(), Some("smith2020"), "the sample item");

    let bad = preview_formula(&db, "auth.bogus", None).expect("preview");
    assert!(!bad.ok);
    assert!(
        bad.error
            .as_deref()
            .unwrap_or("")
            .contains("unknown filter"),
        "{bad:?}"
    );
    assert!(bad.position.is_some());

    let upper = preview_formula(&db, "auth.upper + year", Some(&a)).expect("preview");
    assert!(upper.ok);
    assert_eq!(upper.preview.as_deref(), Some("SMITH2020"));

    let unknown = preview_formula(&db, "nope", Some(&a)).expect("preview");
    assert!(!unknown.ok);
}

#[test]
fn changing_the_formula_leaves_keys_alone_until_refresh_and_the_stale_count_says_how_many_are_old()
{
    let db = library();
    let a = add(&db, paper("Deep learning for radiology"));
    let mut pinned = paper("Other thing");
    pinned["citationKey"] = json!("pinnedB");
    let b = add(&db, pinned);
    key_is(&db, &a, "smithDeepLearningRadiology2020", false);
    assert_eq!(stale_key_count(&db).expect("stale count"), 0);

    settings(&db, json!({ "citekeyFormat": "auth.lower + year" }));
    key_is(&db, &a, "smithDeepLearningRadiology2020", false);
    assert_eq!(
        stale_key_count(&db).expect("stale count"),
        1,
        "pinned keys are never stale"
    );

    assert!(refresh_citation_keys(&db, None).expect("refresh") > 0);
    key_is(&db, &a, "smith2020", false);
    key_is(&db, &b, "pinnedB", true);
    assert_eq!(stale_key_count(&db).expect("stale count"), 0);
}

#[test]
fn backfill_generates_keys_for_items_that_never_had_one() {
    let db = library();
    let data = json!({
        "key": "OLDITEM1",
        "itemType": "book",
        "title": "Old Book",
        "creators": [{ "creatorType": "author", "lastName": "Li" }],
        "date": "1990"
    })
    .to_string();
    db.execute(
        "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted, library_id)
         VALUES('OLDITEM1', 'book', NULL, 'Old Book', 'Li', 1990, NULL, ?, '2024-02-01T00:00:00Z', '2024-02-01T00:00:00Z', 0, 1)",
        &[SqlValue::Text(data)],
    )
    .expect("raw insert");
    db.execute("DELETE FROM bbt_dirty", &[])
        .expect("clear dirty");
    db.execute("DELETE FROM bbt_keys", &[]).expect("clear keys");

    assert_eq!(backfill_keys(&db).expect("backfill"), 1);
    key_is(&db, "OLDITEM1", "liOldBook1990", false);
    assert_eq!(
        backfill_keys(&db).expect("backfill again"),
        0,
        "nothing is left to do"
    );
}

#[test]
fn settings_round_trip_and_validation() {
    let db = library();
    assert_eq!(settings_of(&db).auto_pin_delay, 0.0);
    assert_eq!(settings(&db, json!({ "autoPinDelay": 600 })).auto_pin_delay, 600.0);
    assert_eq!(settings_of(&db).auto_pin_delay, 600.0);
    assert_eq!(
        settings_of(&db).citekey_format,
        "auth.lower + shorttitle(3,3) + year"
    );

    let saved = settings(&db, json!({ "quickCopy": "pandoc", "autoExportDelay": 2 }));
    assert_eq!(saved.quick_copy, QuickCopyFormat::Pandoc);
    assert_eq!(saved.auto_export_delay, 2.0);
    assert_eq!(
        settings_of(&db).quick_copy,
        QuickCopyFormat::Pandoc,
        "stored, not only returned"
    );

    let reject = |patch: Value, needle: &str| {
        let (status, message) = rejected(set_bbt_settings(
            &db,
            patch.as_object().expect("settings patch is an object"),
        ));
        assert_eq!(status, 400, "{needle}");
        assert!(message.contains(needle), "{needle}: {message}");
    };
    reject(json!({ "nope": 1 }), "unknown setting");
    reject(json!({ "citekeyFold": "yes" }), "citekeyFold");
    reject(json!({ "quickCopy": "wrongformat" }), "quick copy");
    reject(json!({ "autoExportDelay": -1 }), "autoExportDelay");
    reject(json!({ "autoPinDelay": -1 }), "autoPinDelay");
    reject(json!({ "autoPinDelay": 86401 }), "autoPinDelay");
    assert_eq!(
        settings_of(&db).quick_copy,
        QuickCopyFormat::Pandoc,
        "a rejected patch stores nothing"
    );
}

#[test]
fn auto_pin_waits_for_quiet_items_and_preserves_existing_pins() {
    let db = library();
    let old = add(&db, paper("Old"));
    let fresh = add(&db, paper("Fresh"));
    let pinned = add(&db, paper("Pinned"));
    pin_key(&db, &pinned, Some("fixedKey")).expect("pin");
    flush_keys(&db).expect("generate keys");
    db.execute(
        "UPDATE items SET date_modified = '2020-01-01T00:00:00Z' WHERE key IN (?, ?)",
        &[SqlValue::Text(old.clone()), SqlValue::Text(pinned.clone())],
    ).expect("age items");
    assert_eq!(auto_pin_due(&db).expect("disabled"), 0);
    assert!(!key_info(&db, &old).unwrap().unwrap().pinned);
    settings(&db, json!({ "autoPinDelay": 600 }));
    assert_eq!(auto_pin_due(&db).expect("pin due"), 1);
    assert!(key_info(&db, &old).unwrap().unwrap().pinned);
    assert!(!key_info(&db, &fresh).unwrap().unwrap().pinned);
    key_is(&db, &pinned, "fixedKey", true);
    assert_eq!(auto_pin_due(&db).expect("already pinned"), 0);
}

// ---------------------------------------------------------------- /api/bbt over handle_bbt_api

fn api(
    db: &dyn SqlBackend,
    method: &str,
    path: &str,
    query: &[(&str, &str)],
    body: Option<Value>,
) -> (u16, Value) {
    let mut headers = BTreeMap::new();
    let bytes = body.map(|b| serde_json::to_vec(&b).expect("encode body"));
    if bytes.is_some() {
        headers.insert("content-type".to_owned(), "application/json".to_owned());
    }
    let req = ApiRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query: query
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        headers,
        body: bytes,
    };
    let res = handle_bbt_api(db, &req).expect("a /api/bbt route");
    (
        res.status,
        serde_json::from_slice(&res.body).unwrap_or(Value::Null),
    )
}

#[test]
fn http_api_settings_formula_keys_pin_unpin_refresh_cite_and_auto_exports() {
    let dir = TempDir::new();
    let db = library();
    let a = add(&db, paper("Alpha beta gamma"));

    let (status, current) = api(&db, "GET", "/api/bbt/settings", &[], None);
    assert_eq!(status, 200);
    assert_eq!(
        current["citekeyFormat"],
        "auth.lower + shorttitle(3,3) + year"
    );

    let (status, _) = api(
        &db,
        "POST",
        "/api/bbt/settings",
        &[],
        Some(json!({ "patch": { "citekeyFormat": "auth.nope" } })),
    );
    assert_eq!(status, 400, "a bad formula is refused");

    let (_, preview) = api(
        &db,
        "POST",
        "/api/bbt/formula",
        &[],
        Some(json!({ "formula": "auth.upper + year", "itemKey": a })),
    );
    assert_eq!(preview["preview"], "SMITH2020");
    let (_, broken) = api(
        &db,
        "POST",
        "/api/bbt/formula",
        &[],
        Some(json!({ "formula": "(" })),
    );
    assert_eq!(broken["ok"], false);

    let (_, keys) = api(&db, "GET", "/api/bbt/keys", &[("items", a.as_str())], None);
    assert_eq!(
        keys["keys"][&a],
        json!({ "key": "smithAlphaBetaGamma2020", "pinned": false })
    );

    let (_, pinned) = api(
        &db,
        "POST",
        "/api/bbt/pin",
        &[],
        Some(json!({ "itemKey": a })),
    );
    assert_eq!(
        pinned,
        json!({ "key": "smithAlphaBetaGamma2020", "pinned": true })
    );
    let (_, unpinned) = api(
        &db,
        "POST",
        "/api/bbt/unpin",
        &[],
        Some(json!({ "itemKey": a })),
    );
    assert_eq!(
        unpinned,
        json!({ "key": "smithAlphaBetaGamma2020", "pinned": false })
    );

    let (_, saved) = api(
        &db,
        "POST",
        "/api/bbt/settings",
        &[],
        Some(json!({ "patch": { "citekeyFormat": "auth.lower + year" } })),
    );
    assert_eq!(saved["staleKeys"], 1);
    let (_, refreshed) = api(
        &db,
        "POST",
        "/api/bbt/refresh",
        &[],
        Some(json!({ "items": [a] })),
    );
    assert_eq!(refreshed["updated"], 1);
    let (_, keys) = api(&db, "GET", "/api/bbt/keys", &[("items", a.as_str())], None);
    assert_eq!(keys["keys"][&a]["key"], "smith2020");

    let (_, pandoc) = api(
        &db,
        "POST",
        "/api/bbt/cite",
        &[],
        Some(json!({ "items": [a], "format": "pandoc" })),
    );
    assert_eq!(pandoc["text"], "[@smith2020]");
    let (_, latex) = api(
        &db,
        "POST",
        "/api/bbt/cite",
        &[],
        Some(json!({ "items": [a] })),
    );
    assert_eq!(latex["text"], "\\cite{smith2020}");

    let (status, created) = api(
        &db,
        "POST",
        "/api/bbt/autoexports",
        &[],
        Some(json!({
            "path": dir.path(&["api.bib"]),
            "format": "betterbiblatex",
            "scope": { "type": "library" }
        })),
    );
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["status"], "done");
    let id = created["id"].as_i64().expect("export id");
    let (_, listed) = api(&db, "GET", "/api/bbt/autoexports", &[], None);
    assert_eq!(listed["exports"].as_array().map(Vec::len), Some(1));
    let (_, ran) = api(
        &db,
        "POST",
        "/api/bbt/autoexports/run",
        &[],
        Some(json!({ "id": id })),
    );
    assert_eq!(ran["status"], "done");
    let (_, removed) = api(
        &db,
        "POST",
        "/api/bbt/autoexports/remove",
        &[],
        Some(json!({ "id": id })),
    );
    assert_eq!(removed["removed"], true);
    let (_, removed_again) = api(
        &db,
        "POST",
        "/api/bbt/autoexports/remove",
        &[],
        Some(json!({ "id": id })),
    );
    assert_eq!(removed_again["removed"], false);

    let (status, _) = api(&db, "GET", "/api/bbt/no-such-route", &[], None);
    assert_eq!(status, 404);
}
