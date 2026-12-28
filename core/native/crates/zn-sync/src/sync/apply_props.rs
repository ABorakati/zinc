//! Property tests for `apply_changes_with`: remote JSON that reaches the library from outside
//! (the Web API pull and the local Zotero pull) must never corrupt it. Ported from
//! `core/test/fuzz/apply.fuzz.test.ts`.
//!
//! The generator is a small deterministic xorshift (no extra crates). Settings:
//! - `ZN_FUZZ_SEED`: `u64`, decimal or `0x...` hex (default: a fixed seed, so runs repeat)
//! - `ZN_FUZZ_RUNS`: cases per property (default 60)
//! - `ZN_FUZZ_CASE`: replay one case index
//!
//! A failure prints `[fuzz] FAILED <property>` and the seed and case to replay.

use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Map, Value};
use zn_base::traits::SqlBackend;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::{FilesConfig, NativeFs};

use super::apply::{apply_changes_with, ApplyReport, RemoteChanges};
use super::protocol::{EntityType, ZoteroDelete, ZoteroUpsert};

const DEFAULT_SEED: u64 = 0x5A49_4E43_A991_0033;
const DEFAULT_RUNS: usize = 60;
const NOW: &str = "2026-06-10T00:00:00Z";

// ---------------------------------------------------------------------------------------------
// Deterministic generator and runner
// ---------------------------------------------------------------------------------------------

struct Prng(u64);

impl Prng {
    fn new(seed: u64) -> Self {
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let state = z ^ (z >> 31);
        Self(if state == 0 {
            0xD1B5_4A32_D192_ED03
        } else {
            state
        })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        if n <= 1 {
            0
        } else {
            (self.next() as usize) % n
        }
    }

    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }

    fn pick_s(&mut self, xs: &[&str]) -> String {
        (*self.pick(xs)).to_owned()
    }

    /// One time in ten, replace the value with arbitrary JSON of the wrong shape.
    fn or_junk(&mut self, v: Value) -> Value {
        if self.chance(1, 10) {
            self.junk(2)
        } else {
            v
        }
    }

    fn junk(&mut self, depth: usize) -> Value {
        let kinds = if depth == 0 { 5 } else { 7 };
        match self.below(kinds) {
            0 => Value::Null,
            1 => json!(self.below(2) == 0),
            2 => json!(self.below(2000) as i64 - 1000),
            3 => json!(self.pick_s(TEXTS)),
            4 => json!(self.text()),
            5 => {
                let n = self.below(3);
                let mut out = Vec::new();
                for _ in 0..n {
                    out.push(self.junk(depth - 1));
                }
                Value::Array(out)
            }
            _ => {
                let n = self.below(3);
                let mut m = Map::new();
                for _ in 0..n {
                    let k = self.pick_s(&["a", "b", "tag", "type", "x"]);
                    let v = self.junk(depth - 1);
                    m.insert(k, v);
                }
                Value::Object(m)
            }
        }
    }

    fn text(&mut self) -> String {
        if self.chance(1, 3) {
            return self.pick_s(TEXTS);
        }
        const ALPHABET: &[&str] = &[
            "a", "b", "Z", "0", " ", "-", ".", "<", "&", "\"", "'", "\\", "{", "é", "ß", "日",
            "😀", "\u{202E}", "\n",
        ];
        let n = self.below(31);
        let mut s = String::new();
        for _ in 0..n {
            s.push_str(self.pick(ALPHABET));
        }
        s
    }
}

const TEXTS: &[&str] = &[
    "",
    "A study &#99999999; of &#x110000; things",
    "<b>x</b>",
    "ß",
    "{\\'e}",
    "plain title",
    "Müller",
];

fn parse_seed(raw: &str) -> Option<u64> {
    let t = raw.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok();
    }
    t.parse::<u64>().ok()
}

fn fnv1a(s: &str) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325_u64;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

/// Runs `body` for every case with its own seeded generator; names the replay on failure.
fn run_cases(name: &str, mut body: impl FnMut(&mut Prng, usize)) {
    let seed = std::env::var("ZN_FUZZ_SEED")
        .ok()
        .and_then(|s| parse_seed(&s))
        .unwrap_or(DEFAULT_SEED);
    let runs = std::env::var("ZN_FUZZ_RUNS")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_RUNS);
    let single = std::env::var("ZN_FUZZ_CASE")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok());
    let (start, end) = match single {
        Some(i) => (i, i + 1),
        None => (0, runs),
    };
    let name_hash = fnv1a(name);
    for case in start..end {
        let case_seed =
            seed ^ name_hash.rotate_left(17) ^ (case as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut rng = Prng::new(case_seed);
        let res = catch_unwind(AssertUnwindSafe(|| body(&mut rng, case)));
        if let Err(payload) = res {
            eprintln!(
                "[fuzz] FAILED {name}\n  replay: ZN_FUZZ_SEED={seed} ZN_FUZZ_CASE={case} cargo test --offline --manifest-path core/native/Cargo.toml -p zn-sync apply_props::{name} -- --exact --nocapture"
            );
            resume_unwind(payload);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

static SEQ: AtomicU64 = AtomicU64::new(1);

/// A throwaway Zotero data folder with a `storage/` folder holding one `paper.pdf` per key.
struct Zdir(PathBuf);

impl Zdir {
    fn new() -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zn-apply-props-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("storage")).unwrap();
        for key in KEYS {
            let sub = dir.join("storage").join(key);
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("paper.pdf"), b"%PDF-1.4 stored").unwrap();
        }
        Self(dir)
    }

    fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Zdir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn library() -> RusqliteBackend {
    crate::sync::link::linked_library(":memory:")
}

fn apply(
    db: &dyn SqlBackend,
    dir: &Zdir,
    changes: &RemoteChanges,
) -> zn_base::error::CoreResult<ApplyReport> {
    apply_changes_with(
        db,
        changes,
        &dir.path(),
        1,
        Some(&NativeFs),
        &FilesConfig::default(),
        None,
        NOW,
    )
}

fn upsert(entity_type: EntityType, key: &str, data: Value, dm: &str) -> ZoteroUpsert {
    ZoteroUpsert {
        entity_type,
        key: key.to_owned(),
        data: data.as_object().cloned().unwrap_or_default(),
        date_modified: dm.to_owned(),
        cached: None,
    }
}

fn delete(entity_type: EntityType, key: &str) -> ZoteroDelete {
    ZoteroDelete {
        entity_type,
        key: key.to_owned(),
    }
}

const TABLES: &[&str] = &[
    "items",
    "collections",
    "collection_items",
    "item_tags",
    "attachments",
    "annotations",
    "zotero_base",
    "zotero_outbox",
    "sync_conflicts",
];

/// Row counts of every table the apply touches: a failed apply must leave them as they were.
fn counts(db: &dyn SqlBackend) -> Vec<i64> {
    TABLES
        .iter()
        .map(|t| {
            db.query_rows(&format!("SELECT count(*) AS n FROM {t}"), &[])
                .unwrap()[0]
                .get_i64("n")
                .unwrap()
        })
        .collect()
}

fn rows(db: &dyn SqlBackend, sql: &str) -> Vec<zn_base::traits::SqlRow> {
    db.query_rows(sql, &[]).unwrap()
}

/// The structure the rest of the app relies on.
fn expect_healthy(db: &dyn SqlBackend) {
    let integrity: Vec<String> = rows(db, "PRAGMA integrity_check")
        .iter()
        .map(|r| r.get_str("integrity_check").unwrap_or("?").to_owned())
        .collect();
    assert_eq!(integrity, vec!["ok".to_owned()], "integrity_check");
    assert!(
        rows(db, "PRAGMA foreign_key_check").is_empty(),
        "foreign_key_check found broken references"
    );
    assert!(
        rows(db, "SELECT key FROM items WHERE parent_key = key").is_empty(),
        "an item is its own parent"
    );
    assert!(
        rows(
            db,
            "SELECT c.key FROM items c JOIN items p ON p.key = c.parent_key WHERE p.parent_key IS NOT NULL"
        )
        .is_empty(),
        "an item is the child of a child"
    );
    assert!(
        rows(db, "SELECT key FROM collections WHERE parent_key = key").is_empty(),
        "a collection is its own parent"
    );
    let cycle = rows(
        db,
        "WITH RECURSIVE up(start, key, depth) AS (
            SELECT key, parent_key, 1 FROM collections WHERE parent_key IS NOT NULL
            UNION SELECT up.start, c.parent_key, up.depth + 1 FROM up JOIN collections c ON c.key = up.key
              WHERE c.parent_key IS NOT NULL AND up.depth < 1000)
         SELECT start FROM up WHERE key = start LIMIT 1",
    );
    assert!(cycle.is_empty(), "collections form a loop");
    for r in rows(db, "SELECT key, data FROM items") {
        let key = r.get_str("key").unwrap().to_owned();
        let d: Value = serde_json::from_str(r.get_str("data").unwrap())
            .unwrap_or_else(|e| panic!("item {key} holds invalid JSON: {e}"));
        assert_eq!(
            d["key"],
            json!(key),
            "the JSON key of {key} differs from its row key"
        );
        assert!(d["itemType"].is_string(), "item {key} has no itemType: {d}");
    }
    for r in rows(db, "SELECT key, data FROM annotations") {
        let key = r.get_str("key").unwrap().to_owned();
        serde_json::from_str::<Value>(r.get_str("data").unwrap())
            .unwrap_or_else(|e| panic!("annotation {key} holds invalid JSON: {e}"));
    }
}

// ---------------------------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------------------------

const KEYS: [&str; 5] = ["AAAAAAA1", "BBBBBBB2", "CCCCCCC3", "DDDDDDD4", "EEEEEEE5"];
const CKEYS: [&str; 3] = ["COLLAAA1", "COLLBBB2", "COLLCCC3"];
const HOSTILE: [&str; 10] = [
    "../evil",
    "..\\evil",
    "a/b",
    "C:\\x",
    "",
    " ",
    "x'; DROP TABLE items;--",
    "\0",
    "\u{202e}",
    "con",
];

fn gen_key(r: &mut Prng, pool: &[&str]) -> String {
    if r.chance(1, 13) {
        if r.chance(1, 12) {
            "A".repeat(300)
        } else {
            r.pick_s(&HOSTILE)
        }
    } else {
        r.pick_s(pool)
    }
}

fn gen_date(r: &mut Prng) -> String {
    if r.chance(1, 2) {
        r.pick_s(&[
            "2020-05-17T10:00:00Z",
            "2021-01-01 00:00:00",
            "not a date",
            "",
            "0000-00-00",
            "2020-13-45T99:99:99Z",
        ])
    } else {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            2000 + r.below(31),
            1 + r.below(12),
            1 + r.below(28),
            r.below(24),
            r.below(60),
            r.below(60)
        )
    }
}

/// Puts `v` under `k` in about `num/den` of the cases; sometimes with the wrong shape.
fn maybe(r: &mut Prng, m: &mut Map<String, Value>, k: &str, v: Value, num: usize, den: usize) {
    if r.chance(num, den) {
        let v = r.or_junk(v);
        m.insert(k.to_owned(), v);
    }
}

fn gen_item_json(r: &mut Prng) -> Map<String, Value> {
    let mut m = Map::new();
    let v = json!(r.pick_s(&[
        "journalArticle",
        "book",
        "note",
        "attachment",
        "webpage",
        "weirdType"
    ]));
    maybe(r, &mut m, "itemType", v, 9, 10);
    let v = json!(r.text());
    maybe(r, &mut m, "title", v, 1, 2);
    let v = json!(r.below(1001));
    maybe(r, &mut m, "version", v, 1, 2);
    let v = json!(gen_date(r));
    maybe(r, &mut m, "dateAdded", v, 1, 2);
    let v = json!(gen_date(r));
    maybe(r, &mut m, "dateModified", v, 1, 2);
    let v = json!(r.text());
    maybe(r, &mut m, "date", v, 1, 2);

    let n = r.below(4);
    let mut creators = Vec::new();
    for _ in 0..n {
        let mut c = Map::new();
        let v = json!(r.pick_s(&["author", "editor"]));
        maybe(r, &mut c, "creatorType", v, 1, 2);
        let v = json!(r.text());
        maybe(r, &mut c, "firstName", v, 1, 2);
        let v = json!(r.text());
        maybe(r, &mut c, "lastName", v, 1, 2);
        let v = json!(r.text());
        maybe(r, &mut c, "name", v, 1, 2);
        creators.push(Value::Object(c));
    }
    maybe(r, &mut m, "creators", Value::Array(creators), 1, 2);

    let n = r.below(5);
    let mut tags = Vec::new();
    for _ in 0..n {
        let t = if r.chance(1, 2) {
            let v = json!(r.text());
            r.or_junk(v)
        } else {
            let mut o = Map::new();
            let v = json!(r.text());
            maybe(r, &mut o, "tag", v, 9, 10);
            let v = json!(r.below(2));
            maybe(r, &mut o, "type", v, 1, 2);
            Value::Object(o)
        };
        tags.push(t);
    }
    maybe(r, &mut m, "tags", Value::Array(tags), 1, 2);

    let n = r.below(4);
    let mut colls = Vec::new();
    for _ in 0..n {
        let k = gen_key(r, &CKEYS);
        colls.push(r.or_junk(json!(k)));
    }
    maybe(r, &mut m, "collections", Value::Array(colls), 1, 2);
    maybe(r, &mut m, "relations", json!({}), 1, 3);
    let parent = if r.chance(1, 5) {
        json!(false)
    } else {
        json!(gen_key(r, &KEYS))
    };
    maybe(r, &mut m, "parentItem", parent, 1, 3);
    let v = json!(r.pick(&[0, 1]));
    maybe(r, &mut m, "deleted", v, 1, 4);
    let v = json!(r.below(2) == 0);
    maybe(r, &mut m, "inPublications", v, 1, 4);
    let v = json!(r.pick_s(&["imported_file", "imported_url", "linked_file", "linked_url"]));
    maybe(r, &mut m, "linkMode", v, 1, 2);
    let v = json!(r.pick_s(&["application/pdf", "text/html", ""]));
    maybe(r, &mut m, "contentType", v, 1, 2);
    let v = json!(r.pick_s(&[
        "paper.pdf",
        "../../../secret.txt",
        "..\\x",
        "a/b.pdf",
        "",
        "con",
        "x\0y"
    ]));
    maybe(r, &mut m, "filename", v, 1, 2);
    let v = json!(r.pick_s(&[
        "storage:paper.pdf",
        "C:\\Users\\x\\f.pdf",
        "/etc/passwd",
        "attachments:a/b.pdf",
        ""
    ]));
    maybe(r, &mut m, "path", v, 1, 2);
    let v = json!(r.pick_s(&["https://example.org/", "", "javascript:alert(1)"]));
    maybe(r, &mut m, "url", v, 1, 3);
    let v = json!(r.text());
    maybe(r, &mut m, "note", v, 1, 3);
    let v = json!(r.text());
    maybe(r, &mut m, "extra", v, 1, 3);
    let v = json!(r.text());
    maybe(r, &mut m, "DOI", v, 1, 3);
    let v = json!(r.text());
    maybe(r, &mut m, "publicationTitle", v, 1, 3);
    let v = json!(r.text());
    maybe(r, &mut m, "abstractNote", v, 1, 3);
    m
}

fn gen_changes(r: &mut Prng) -> RemoteChanges {
    let n = r.below(9);
    let mut upserts = Vec::new();
    for _ in 0..n {
        match r.below(9) {
            0..=5 => {
                let key = gen_key(r, &KEYS);
                let mut data = gen_item_json(r);
                if r.chance(4, 5) {
                    data.insert("key".to_owned(), json!(key));
                }
                let dm = gen_date(r);
                upserts.push(upsert(EntityType::Item, &key, Value::Object(data), &dm));
            }
            6 | 7 => {
                let key = gen_key(r, &CKEYS);
                let mut data = Map::new();
                let v = json!(r.text());
                maybe(r, &mut data, "name", v, 9, 10);
                let parent = if r.chance(1, 4) {
                    json!(false)
                } else {
                    json!(gen_key(r, &CKEYS))
                };
                maybe(r, &mut data, "parentCollection", parent, 1, 2);
                let v = json!(r.below(100));
                maybe(r, &mut data, "version", v, 1, 2);
                if r.chance(4, 5) {
                    data.insert("key".to_owned(), json!(key));
                }
                let dm = gen_date(r);
                upserts.push(upsert(
                    EntityType::Collection,
                    &key,
                    Value::Object(data),
                    &dm,
                ));
            }
            _ => {
                let key = gen_key(r, &KEYS);
                let mut data = Map::new();
                let parent = json!(gen_key(r, &KEYS));
                maybe(r, &mut data, "parentItem", parent, 9, 10);
                let v = json!(r.pick_s(&["highlight", "note"]));
                maybe(r, &mut data, "type", v, 1, 2);
                let v = r.junk(2);
                data.insert("position".to_owned(), v);
                let v = json!(r.text());
                maybe(r, &mut data, "comment", v, 1, 2);
                if r.chance(4, 5) {
                    data.insert("key".to_owned(), json!(key));
                }
                let dm = gen_date(r);
                upserts.push(upsert(
                    EntityType::Annotation,
                    &key,
                    Value::Object(data),
                    &dm,
                ));
            }
        }
    }
    let n = r.below(4);
    let mut deletes = Vec::new();
    for _ in 0..n {
        let et = *r.pick(&[
            EntityType::Item,
            EntityType::Collection,
            EntityType::Annotation,
        ]);
        let key = if r.chance(1, 2) {
            gen_key(r, &KEYS)
        } else {
            gen_key(r, &CKEYS)
        };
        deletes.push(delete(et, &key));
    }
    RemoteChanges { upserts, deletes }
}

// ---------------------------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------------------------

#[test]
fn random_and_malformed_remote_changes_never_corrupt_the_library() {
    // One library for the whole run: state accumulates, so updates, conflicts and deletes of
    // known keys happen too.
    let db = library();
    let dir = Zdir::new();
    run_cases(
        "random_and_malformed_remote_changes_never_corrupt_the_library",
        |r, _| {
            let batches = 1 + r.below(3);
            for _ in 0..batches {
                let changes = gen_changes(r);
                let before = counts(&db);
                match apply(&db, &dir, &changes) {
                    Ok(_) => {}
                    Err(e) => {
                        assert_eq!(
                            counts(&db),
                            before,
                            "apply failed ({e:?}) and left partial writes"
                        );
                        panic!(
                            "apply failed instead of skipping the bad object: {e:?}\n{changes:?}"
                        );
                    }
                }
                expect_healthy(&db);
            }
        },
    );
}

#[test]
fn no_attachment_path_points_outside_the_storage_folder_or_the_linked_file_the_server_named() {
    run_cases(
        "no_attachment_path_points_outside_the_storage_folder_or_the_linked_file_the_server_named",
        |r, _| {
            let db = library();
            let dir = Zdir::new();
            let batches = 1 + r.below(2);
            for _ in 0..batches {
                let changes = gen_changes(r);
                apply(&db, &dir, &changes)
                    .unwrap_or_else(|e| panic!("apply failed: {e:?}\n{changes:?}"));
            }
            let storage = dir.path().replace('\\', "/").to_ascii_lowercase() + "/storage";
            for row in rows(&db, "SELECT item_key, link_mode, path FROM attachments") {
                let Some(path) = row.get_str("path").filter(|p| !p.is_empty()) else {
                    continue;
                };
                if row.get_str("link_mode") == Some("linked_file") {
                    continue;
                }
                let norm = path.replace('\\', "/").to_ascii_lowercase();
                assert!(
                    norm.starts_with(&storage),
                    "{} ({:?}) points outside the storage folder: {path}",
                    row.get_str("item_key").unwrap_or("?"),
                    row.get_str("link_mode")
                );
            }
        },
    );
}

/// What the library holds about items, collections and tags, as one comparable text.
fn shape(db: &dyn SqlBackend) -> Vec<String> {
    [
        "SELECT json_group_array(json_array(key, item_type, parent_key, title, deleted)) AS j FROM (SELECT key, item_type, parent_key, title, deleted FROM items ORDER BY key)",
        "SELECT json_group_array(json_array(key, name, parent_key)) AS j FROM (SELECT key, name, parent_key FROM collections ORDER BY key)",
        "SELECT json_group_array(json_array(collection_key, item_key)) AS j FROM (SELECT collection_key, item_key FROM collection_items ORDER BY 1, 2)",
        "SELECT json_group_array(json_array(item_key, tag, type)) AS j FROM (SELECT item_key, tag, type FROM item_tags ORDER BY 1, 2)",
    ]
    .iter()
    .map(|sql| rows(db, sql)[0].get_str("j").unwrap_or("").to_owned())
    .collect()
}

#[test]
fn the_same_changes_applied_twice_give_the_same_library() {
    run_cases(
        "the_same_changes_applied_twice_give_the_same_library",
        |r, _| {
            let db = library();
            let dir = Zdir::new();
            let changes = gen_changes(r);
            apply(&db, &dir, &changes)
                .unwrap_or_else(|e| panic!("first apply failed: {e:?}\n{changes:?}"));
            let once = shape(&db);
            apply(&db, &dir, &changes)
                .unwrap_or_else(|e| panic!("second apply failed: {e:?}\n{changes:?}"));
            assert_eq!(
                shape(&db),
                once,
                "a second apply changed the library\n{changes:?}"
            );
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Regressions found by the fuzzer in the old implementation
// ---------------------------------------------------------------------------------------------

fn changes(upserts: Vec<ZoteroUpsert>, deletes: Vec<ZoteroDelete>) -> RemoteChanges {
    RemoteChanges { upserts, deletes }
}

#[test]
fn two_collections_that_name_each_other_as_parent_do_not_loop() {
    let db = library();
    let dir = Zdir::new();
    let t = "2020-01-01T00:00:00Z";
    apply(
        &db,
        &dir,
        &changes(
            vec![
                upsert(
                    EntityType::Collection,
                    "COLLAAA1",
                    json!({ "name": "a", "parentCollection": "COLLBBB2" }),
                    t,
                ),
                upsert(
                    EntityType::Collection,
                    "COLLBBB2",
                    json!({ "name": "b", "parentCollection": "COLLAAA1" }),
                    t,
                ),
            ],
            vec![],
        ),
    )
    .unwrap();
    expect_healthy(&db);
    apply(
        &db,
        &dir,
        &changes(vec![], vec![delete(EntityType::Collection, "COLLAAA1")]),
    )
    .unwrap();
    expect_healthy(&db);
}

#[test]
fn an_item_that_is_its_own_parent_or_the_child_of_a_child_is_not_stored() {
    let db = library();
    let dir = Zdir::new();
    let note = |key: &str, parent: &str| {
        upsert(
            EntityType::Item,
            key,
            json!({ "itemType": "note", "note": "x", "parentItem": parent }),
            "2020-01-01T00:00:00Z",
        )
    };
    apply(
        &db,
        &dir,
        &changes(
            vec![
                note("AAAAAAA1", "AAAAAAA1"),
                note("BBBBBBB2", "CCCCCCC3"),
                note("CCCCCCC3", "BBBBBBB2"),
            ],
            vec![],
        ),
    )
    .unwrap();
    expect_healthy(&db);
}

#[test]
fn a_linked_file_that_becomes_a_stored_attachment_does_not_keep_its_outside_path() {
    let db = library();
    let dir = Zdir::new();
    apply(
        &db,
        &dir,
        &changes(
            vec![
                upsert(
                    EntityType::Item,
                    "AAAAAAA1",
                    json!({ "itemType": "attachment", "linkMode": "linked_file", "path": "/etc/passwd" }),
                    "2020-05-17T10:00:00Z",
                ),
                upsert(
                    EntityType::Item,
                    "AAAAAAA1",
                    json!({ "itemType": "attachment" }),
                    "0000-00-00",
                ),
            ],
            vec![],
        ),
    )
    .unwrap();
    let r = rows(
        &db,
        "SELECT link_mode, path FROM attachments WHERE item_key = 'AAAAAAA1'",
    );
    assert_eq!(r.len(), 1, "the attachment row is missing");
    assert_eq!(r[0].get_str("link_mode"), Some("imported_file"));
    assert!(
        r[0].get_str("path").is_none_or(str::is_empty)
            || r[0].get_str("path").is_some_and(|p| !p.contains("passwd")),
        "the outside path survived: {:?}",
        r[0].get_str("path")
    );
    expect_healthy(&db);
}

#[test]
fn an_unsafe_key_or_filename_from_the_server_never_reaches_the_file_system() {
    let db = library();
    let dir = Zdir::new();
    let t = "2020-01-01T00:00:00Z";
    apply(
        &db,
        &dir,
        &changes(
            vec![
                upsert(
                    EntityType::Item,
                    "../evil",
                    json!({ "itemType": "attachment", "linkMode": "imported_file", "filename": "x.pdf" }),
                    t,
                ),
                upsert(
                    EntityType::Item,
                    "AAAAAAA1",
                    json!({ "itemType": "attachment", "linkMode": "imported_file", "filename": "../../../etc/passwd" }),
                    t,
                ),
            ],
            vec![],
        ),
    )
    .unwrap();
    assert!(
        rows(
            &db,
            "SELECT key FROM items WHERE key LIKE '%/%' OR key LIKE '%..%'"
        )
        .is_empty(),
        "an unsafe key was stored"
    );
    for row in rows(&db, "SELECT path FROM attachments") {
        assert!(
            row.get_str("path").is_none_or(|p| !p.contains("..")),
            "a stored path climbs out of the folder: {:?}",
            row.get_str("path")
        );
    }
}

#[test]
fn a_bad_object_does_not_stop_the_rest_of_the_batch() {
    let db = library();
    let dir = Zdir::new();
    let t = "2020-01-01T00:00:00Z";
    let report = apply(
        &db,
        &dir,
        &changes(
            vec![
                upsert(
                    EntityType::Item,
                    "AAAAAAA1",
                    json!({ "itemType": { "x": 1 }, "title": { "y": 2 }, "creators": "no", "tags": 5, "collections": 7 }),
                    t,
                ),
                upsert(
                    EntityType::Item,
                    "BBBBBBB2",
                    json!({ "itemType": "book", "title": "Fine" }),
                    t,
                ),
            ],
            vec![],
        ),
    )
    .unwrap();
    let r = rows(&db, "SELECT title FROM items WHERE key = 'BBBBBBB2'");
    assert_eq!(r.len(), 1, "the good object was not stored");
    assert_eq!(r[0].get_str("title"), Some("Fine"));
    assert!(report.applied >= 1, "{report:?}");
    expect_healthy(&db);
}

#[test]
fn counts_helper_sees_every_table() {
    // Guards the fuzz properties above: a renamed table would make `counts` fail loudly here
    // instead of silently weakening the "no partial writes" check.
    let db = library();
    assert_eq!(counts(&db).len(), TABLES.len());
}
