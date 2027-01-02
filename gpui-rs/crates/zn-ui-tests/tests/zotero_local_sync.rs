//! Two-way sync with the Zotero desktop app's library on this computer.
//!
//! The "Zotero" here is a small `zotero.sqlite` the tests generate in a temp folder (the real Zotero
//! tables, triggers and lookup rows for a few item types, written by the same code that writes into a
//! real library), never a real library. The probe that says whether Zotero is open is a stand-in too.
//!
//! Covered: reading everything Zotero holds (collections, items, creators, tags, notes, stored and
//! linked attachments, annotations, relations), writing starts off, writing needs Zotero closed and
//! makes a backup, item type changes, deletions both ways (a linked file is never deleted), conflicts
//! (the newer change wins and the other is listed), a failed write that rolls everything back and
//! pauses until "Sync now", groups staying out of Zotero, and the app side: the switch and the folder
//! persist, reading on start, writing after edits, and the Sync now menu action.

use gpui::{AppContext as _, TestAppContext};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_db::db::libraries::{upsert_group_library, GroupInfo};
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_sync::sync::protocol::{EntityType, WriteOp, ZoteroWrite, ZoteroWriteFile, ZoteroWriter};
use zn_sync::zotero_db::names::ZoteroDbOptions;
use zn_sync::zotero_db::writer::ZoteroDbWriter;
use zn_ui_state::{
    check_zotero_folder, locate_zotero_folders_under, ActiveDialog, AppState, SyncPartner, MenuAction, SyncState,
    ZoteroFolderSource, ZoteroLocalJob, ZoteroLocalReport, ZoteroLocalState,
};
use zn_test_fixtures::TempLibraryFixture;

const SCHEMA_JSON: &str = include_str!("../../../../core/native/crates/zn-base/schema/schema.json");

/// The parts of Zotero's database layout the sync touches (the same layout the writer's own tests use).
const ZOTERO_DDL: &str = "
CREATE TABLE libraries (
    libraryID INTEGER PRIMARY KEY, type TEXT NOT NULL, editable INT DEFAULT 1,
    filesEditable INT DEFAULT 1, version INT DEFAULT 0, storageVersion INT DEFAULT 0,
    lastSync INT DEFAULT 0, archived INT DEFAULT 0, clientVersion INT DEFAULT 0
);
CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
INSERT INTO version VALUES ('userdata', 131), ('compatibility', 9);
CREATE TABLE itemTypesCombined (itemTypeID INTEGER PRIMARY KEY, typeName TEXT NOT NULL UNIQUE, display INT DEFAULT 2, custom INT DEFAULT 0);
CREATE VIEW itemTypes AS SELECT itemTypeID, typeName FROM itemTypesCombined;
CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT NOT NULL UNIQUE, label TEXT, custom INT DEFAULT 0);
CREATE TABLE itemTypeFieldsCombined (itemTypeID INT NOT NULL, fieldID INT NOT NULL, hide INT DEFAULT 0, orderIndex INT DEFAULT 0, PRIMARY KEY (itemTypeID, fieldID));
CREATE TABLE baseFieldMappingsCombined (itemTypeID INT NOT NULL, baseFieldID INT NOT NULL, fieldID INT NOT NULL, PRIMARY KEY (itemTypeID, baseFieldID, fieldID));
CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT NOT NULL UNIQUE);
CREATE TABLE itemTypeCreatorTypes (itemTypeID INT NOT NULL, creatorTypeID INT NOT NULL, primaryField INT DEFAULT 0, PRIMARY KEY (itemTypeID, creatorTypeID));
CREATE TABLE charsets (charsetID INTEGER PRIMARY KEY, charset TEXT NOT NULL UNIQUE);
CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value, PRIMARY KEY (setting, key));
CREATE TABLE items (
    itemID INTEGER PRIMARY KEY AUTOINCREMENT, itemTypeID INT NOT NULL REFERENCES itemTypesCombined(itemTypeID),
    dateAdded TEXT NOT NULL, dateModified TEXT NOT NULL, clientDateModified TEXT NOT NULL,
    libraryID INT NOT NULL REFERENCES libraries(libraryID), key TEXT NOT NULL,
    version INT NOT NULL DEFAULT 0, synced INT NOT NULL DEFAULT 0, clientVersion INT NOT NULL DEFAULT 0,
    UNIQUE (libraryID, key)
);
CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE, dateDeleted TEXT NOT NULL);
CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY AUTOINCREMENT, value UNIQUE, valueNormalized TEXT);
CREATE TABLE itemData (itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, fieldID INT NOT NULL REFERENCES fieldsCombined(fieldID), valueID INT NOT NULL REFERENCES itemDataValues(valueID), PRIMARY KEY (itemID, fieldID));
CREATE TABLE creators (creatorID INTEGER PRIMARY KEY AUTOINCREMENT, firstName TEXT NOT NULL, lastName TEXT NOT NULL, fieldMode INT NOT NULL DEFAULT 0, firstNameNormalized TEXT, lastNameNormalized TEXT);
CREATE TABLE itemCreators (itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, creatorID INT NOT NULL REFERENCES creators(creatorID) ON DELETE CASCADE, creatorTypeID INT NOT NULL DEFAULT 1 REFERENCES creatorTypes(creatorTypeID), orderIndex INT NOT NULL DEFAULT 0, PRIMARY KEY (itemID, creatorID, creatorTypeID, orderIndex), UNIQUE (itemID, orderIndex));
CREATE TABLE tags (tagID INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, nameNormalized TEXT);
CREATE TABLE itemTags (itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, tagID INT NOT NULL REFERENCES tags(tagID) ON DELETE CASCADE, type INT NOT NULL DEFAULT 0, PRIMARY KEY (itemID, tagID));
CREATE TABLE collections (collectionID INTEGER PRIMARY KEY AUTOINCREMENT, collectionName TEXT NOT NULL, parentCollectionID INT REFERENCES collections(collectionID), clientDateModified TEXT NOT NULL, libraryID INT NOT NULL REFERENCES libraries(libraryID), key TEXT NOT NULL, version INT NOT NULL DEFAULT 0, synced INT NOT NULL DEFAULT 0, clientVersion INT NOT NULL DEFAULT 0, UNIQUE (libraryID, key));
CREATE TABLE deletedCollections (collectionID INTEGER PRIMARY KEY REFERENCES collections(collectionID) ON DELETE CASCADE, dateDeleted TEXT NOT NULL);
CREATE TABLE collectionItems (collectionID INT NOT NULL REFERENCES collections(collectionID) ON DELETE CASCADE, itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, orderIndex INT NOT NULL DEFAULT 0, PRIMARY KEY (collectionID, itemID));
CREATE TABLE relationPredicates (predicateID INTEGER PRIMARY KEY AUTOINCREMENT, predicate TEXT UNIQUE);
CREATE TABLE itemRelations (itemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, predicateID INT NOT NULL REFERENCES relationPredicates(predicateID), object TEXT NOT NULL, PRIMARY KEY (itemID, predicateID, object));
CREATE TABLE publicationsItems (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE);
CREATE TABLE itemNotes (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE, parentItemID INT REFERENCES items(itemID) ON DELETE CASCADE, note TEXT, title TEXT);
CREATE TABLE itemAttachments (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE, parentItemID INT REFERENCES items(itemID) ON DELETE CASCADE, linkMode INT, contentType TEXT, charsetID INT REFERENCES charsets(charsetID), path TEXT, syncState INT, storageModTime INT, storageHash TEXT, lastProcessedModificationTime INT, lastRead TEXT);
CREATE TABLE itemAnnotations (itemID INTEGER PRIMARY KEY REFERENCES items(itemID) ON DELETE CASCADE, parentItemID INT NOT NULL REFERENCES items(itemID) ON DELETE CASCADE, type INT, authorName TEXT, text TEXT, textNormalized TEXT, comment TEXT, commentNormalized TEXT, color TEXT, pageLabel TEXT, sortIndex TEXT, position TEXT, isExternal INT);
CREATE TABLE syncDeleteLog (syncObjectTypeID INT NOT NULL, libraryID INT NOT NULL, key TEXT NOT NULL, dateDeleted TEXT NOT NULL, PRIMARY KEY (syncObjectTypeID, libraryID, key));

CREATE TRIGGER trg_itemData_valid_field BEFORE INSERT ON itemData
WHEN NOT EXISTS (SELECT 1 FROM items i JOIN itemTypeFieldsCombined f ON f.itemTypeID = i.itemTypeID WHERE i.itemID = NEW.itemID AND f.fieldID = NEW.fieldID)
BEGIN SELECT RAISE(ABORT, 'itemData fieldID is invalid for item itemTypeID'); END;

CREATE TRIGGER trg_itemCreators_valid_type BEFORE INSERT ON itemCreators
WHEN NOT EXISTS (SELECT 1 FROM items i JOIN itemTypeCreatorTypes c ON c.itemTypeID = i.itemTypeID WHERE i.itemID = NEW.itemID AND c.creatorTypeID = NEW.creatorTypeID)
BEGIN SELECT RAISE(ABORT, 'itemCreators creatorTypeID is invalid for item itemTypeID'); END;

CREATE TRIGGER trg_items_type_change_fields BEFORE UPDATE OF itemTypeID ON items
WHEN EXISTS (SELECT 1 FROM itemData d WHERE d.itemID = NEW.itemID AND d.fieldID NOT IN (SELECT fieldID FROM itemTypeFieldsCombined WHERE itemTypeID = NEW.itemTypeID))
BEGIN SELECT RAISE(ABORT, 'stale itemData fieldID invalid for new itemTypeID'); END;

CREATE TRIGGER trg_items_type_change_creators BEFORE UPDATE OF itemTypeID ON items
WHEN EXISTS (SELECT 1 FROM itemCreators c WHERE c.itemID = NEW.itemID AND c.creatorTypeID NOT IN (SELECT creatorTypeID FROM itemTypeCreatorTypes WHERE itemTypeID = NEW.itemTypeID))
BEGIN SELECT RAISE(ABORT, 'stale itemCreators creatorTypeID invalid for new itemTypeID'); END;
";

/// The item types the tests use (the lookup rows come from the shipped Zotero schema file).
const ITEM_TYPES: [&str; 7] = [
    "journalArticle",
    "book",
    "webpage",
    "document",
    "note",
    "attachment",
    "annotation",
];

static SEQ: AtomicU64 = AtomicU64::new(1);

fn closed() -> bool {
    false
}

fn open() -> bool {
    true
}

fn ensure_id(
    db: &RusqliteBackend,
    ids: &mut HashMap<String, i64>,
    insert_sql: &str,
    name: &str,
) -> i64 {
    if let Some(&id) = ids.get(name) {
        return id;
    }
    let id = ids.len() as i64 + 1;
    ids.insert(name.to_owned(), id);
    db.execute(
        insert_sql,
        &[SqlValue::Integer(id), SqlValue::Text(name.to_owned())],
    )
    .expect("insert lookup row");
    id
}

fn seed_lookups(db: &RusqliteBackend) {
    db.execute(
        "INSERT INTO libraries (libraryID, type, clientVersion) VALUES (1, 'user', 100)",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO charsets (charsetID, charset) VALUES (1, 'utf-8')",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO settings (setting, key, value) VALUES ('account', 'userID', '12345')",
        &[],
    )
    .unwrap();

    let schema: Value = serde_json::from_str(SCHEMA_JSON).unwrap();
    let mut field_ids: HashMap<String, i64> = HashMap::new();
    let mut creator_ids: HashMap<String, i64> = HashMap::new();
    let creator_sql = "INSERT INTO creatorTypes (creatorTypeID, creatorType) VALUES (?, ?)";
    let field_sql = "INSERT INTO fieldsCombined (fieldID, fieldName) VALUES (?, ?)";
    db.execute_batch("BEGIN").unwrap();
    ensure_id(db, &mut creator_ids, creator_sql, "author");
    let mut type_id = 0i64;
    for t in schema["itemTypes"].as_array().unwrap() {
        let name = t["itemType"].as_str().unwrap();
        if !ITEM_TYPES.contains(&name) {
            continue;
        }
        type_id += 1;
        db.execute(
            "INSERT INTO itemTypesCombined (itemTypeID, typeName) VALUES (?, ?)",
            &[SqlValue::Integer(type_id), SqlValue::Text(name.to_owned())],
        )
        .unwrap();
        for (order, f) in t["fields"].as_array().unwrap().iter().enumerate() {
            let field = f["field"].as_str().unwrap();
            let field_id = ensure_id(db, &mut field_ids, field_sql, field);
            db.execute(
                "INSERT INTO itemTypeFieldsCombined (itemTypeID, fieldID, orderIndex) VALUES (?, ?, ?)",
                &[
                    SqlValue::Integer(type_id),
                    SqlValue::Integer(field_id),
                    SqlValue::Integer(order as i64),
                ],
            )
            .unwrap();
            if let Some(base) = f.get("baseField").and_then(Value::as_str) {
                let base_id = ensure_id(db, &mut field_ids, field_sql, base);
                db.execute(
                    "INSERT INTO baseFieldMappingsCombined (itemTypeID, baseFieldID, fieldID) VALUES (?, ?, ?)",
                    &[
                        SqlValue::Integer(type_id),
                        SqlValue::Integer(base_id),
                        SqlValue::Integer(field_id),
                    ],
                )
                .unwrap();
            }
        }
        for c in t["creatorTypes"].as_array().unwrap() {
            let creator = c["creatorType"].as_str().unwrap();
            let creator_id = ensure_id(db, &mut creator_ids, creator_sql, creator);
            let primary = i64::from(c.get("primary").and_then(Value::as_bool).unwrap_or(false));
            db.execute(
                "INSERT INTO itemTypeCreatorTypes (itemTypeID, creatorTypeID, primaryField) VALUES (?, ?, ?)",
                &[
                    SqlValue::Integer(type_id),
                    SqlValue::Integer(creator_id),
                    SqlValue::Integer(primary),
                ],
            )
            .unwrap();
        }
    }
    db.execute_batch("COMMIT").unwrap();
}

/// A throwaway Zotero data folder: `zotero.sqlite` (generated here) and `storage/`.
pub(crate) struct ZoteroDir {
    dir: PathBuf,
}

impl ZoteroDir {
    pub(crate) fn new(label: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zn-zotero-local-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("storage")).unwrap();
        let me = Self { dir };
        let db = RusqliteBackend::open_file(&me.db_path()).unwrap();
        db.execute_batch(ZOTERO_DDL).unwrap();
        seed_lookups(&db);
        me
    }

    pub(crate) fn path(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }

    fn db_path(&self) -> String {
        self.dir
            .join("zotero.sqlite")
            .to_string_lossy()
            .into_owned()
    }

    fn file(&self, rel: &str, bytes: &[u8]) -> String {
        let file = self.dir.join(rel);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        file.to_string_lossy().into_owned()
    }

    /// Run SQL in Zotero's database the way Zotero would (foreign keys on).
    fn exec(&self, sql: &str) {
        let db = RusqliteBackend::open_file(&self.db_path()).unwrap();
        db.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        db.execute_batch(sql).unwrap();
    }

    fn query(&self, sql: &str, params: &[SqlValue]) -> Vec<SqlRow> {
        let db = RusqliteBackend::open_file(&self.db_path()).unwrap();
        db.query_rows(sql, params).unwrap()
    }

    fn count(&self, sql: &str, key: &str) -> i64 {
        self.query(sql, &[SqlValue::Text(key.to_owned())])[0]
            .get_i64("n")
            .unwrap()
    }

    fn has_item(&self, key: &str) -> bool {
        self.count("SELECT count(*) AS n FROM items WHERE key = ?", key) > 0
    }

    fn title(&self, key: &str) -> Option<String> {
        self.query(
            "SELECT v.value AS v FROM items i
             JOIN itemData d ON d.itemID = i.itemID
             JOIN fieldsCombined f ON f.fieldID = d.fieldID AND f.fieldName = 'title'
             JOIN itemDataValues v ON v.valueID = d.valueID
             WHERE i.key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .first()
        .and_then(|r| r.get_str("v").map(str::to_owned))
    }

    fn type_name(&self, key: &str) -> Option<String> {
        self.query(
            "SELECT t.typeName AS v FROM items i JOIN itemTypesCombined t ON t.itemTypeID = i.itemTypeID WHERE i.key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .first()
        .and_then(|r| r.get_str("v").map(str::to_owned))
    }

    fn backups(&self) -> usize {
        fs::read_dir(self.dir.join("zotero-next-backups"))
            .map(|d| d.flatten().count())
            .unwrap_or(0)
    }

    fn writer(&self) -> ZoteroDbWriter {
        ZoteroDbWriter::new(ZoteroDbOptions {
            data_dir: Some(self.path()),
            is_running: Some(closed),
            keep_backups: Some(2),
            base_attachment_path: Some(None),
            ..Default::default()
        })
    }

    /// Zotero itself saving something.
    fn zotero_saves(&self, writes: Vec<ZoteroWrite>) {
        let out = self.writer().apply(&writes).expect("Zotero saves");
        for r in &out.results {
            assert!(r.ok, "{r:?}");
        }
    }
}

impl Drop for ZoteroDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn upsert(
    entity_type: EntityType,
    key: &str,
    data: Value,
    file: Option<ZoteroWriteFile>,
) -> ZoteroWrite {
    ZoteroWrite {
        entity_type,
        op: WriteOp::Upsert,
        key: key.to_owned(),
        data: Some(data.as_object().cloned().unwrap()),
        file,
        baseline: None,
    }
}

fn paper_data(title: &str, extra: Option<(&str, Value)>) -> Value {
    let mut data = json!({
        "itemType": "journalArticle",
        "title": title,
        "date": "2020-05-01",
        "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Smith" }],
        "tags": [{ "tag": "ml" }, { "tag": "auto-tag", "type": 1 }],
        "collections": ["COLLSUB1"],
        "publicationTitle": "J Test",
        "extra": "seeded in Zotero",
        "relations": { "dc:relation": "http://zotero.org/users/12345/items/BOOK0001" }
    });
    if let Some((k, v)) = extra {
        data[k] = v;
    }
    data
}

/// What a person who used Zotero for a while has: nested collections, an article with an author, tags,
/// a relation and a note, a stored PDF, a linked PDF and an annotation, plus a book.
fn seed_zotero(z: &ZoteroDir) -> (String, String) {
    let incoming = z.file("incoming/paper.pdf", b"%PDF-1.4 stored in Zotero");
    let linked = z.file("linked-files/notes.pdf", b"%PDF-1.4 linked from elsewhere");
    z.zotero_saves(vec![
        upsert(
            EntityType::Collection,
            "COLLTOP1",
            json!({ "name": "Parent", "parentCollection": false }),
            None,
        ),
        upsert(
            EntityType::Collection,
            "COLLSUB1",
            json!({ "name": "Child", "parentCollection": "COLLTOP1" }),
            None,
        ),
        upsert(EntityType::Item, "PAPER001", paper_data("Deep learning for radiology", None), None),
        upsert(
            EntityType::Item,
            "BOOK0001",
            json!({ "itemType": "book", "title": "A book about learning" }),
            None,
        ),
        upsert(
            EntityType::Item,
            "NOTE0001",
            json!({ "itemType": "note", "parentItem": "PAPER001", "note": "<p>a note from Zotero</p>" }),
            None,
        ),
        upsert(
            EntityType::Item,
            "ATT00001",
            json!({
                "itemType": "attachment", "parentItem": "PAPER001", "linkMode": "imported_file",
                "contentType": "application/pdf", "filename": "paper.pdf", "title": "paper.pdf"
            }),
            Some(ZoteroWriteFile {
                path: incoming,
                filename: "paper.pdf".to_owned(),
                content_type: "application/pdf".to_owned(),
            }),
        ),
        upsert(
            EntityType::Item,
            "LINK0001",
            json!({
                "itemType": "attachment", "parentItem": "PAPER001", "linkMode": "linked_file",
                "contentType": "application/pdf", "path": linked, "title": "notes.pdf"
            }),
            None,
        ),
        upsert(
            EntityType::Annotation,
            "ANNO0001",
            json!({
                "parentItem": "ATT00001", "type": "highlight", "text": "quoted text", "comment": "first thoughts",
                "color": "#ffd400", "pageLabel": "1", "sortIndex": "00000|000100|00000",
                "position": { "pageIndex": 0, "rects": [[10, 20, 30, 40]] }, "tags": []
            }),
            None,
        ),
    ]);
    (z.path(), linked)
}

fn sync(
    fixture: &TempLibraryFixture,
    z: &ZoteroDir,
    job: ZoteroLocalJob,
    running: fn() -> bool,
) -> ZoteroLocalReport {
    AppState::zotero_local_sync_job(
        fixture.db_path_str().unwrap(),
        &z.path(),
        job,
        Some(running),
    )
    .expect("sync job")
}

fn count(db: &dyn SqlBackend, sql: &str) -> i64 {
    db.query_rows(sql, &[]).unwrap()[0].get_i64("n").unwrap()
}

fn text(db: &dyn SqlBackend, sql: &str) -> Option<String> {
    db.query_rows(sql, &[])
        .unwrap()
        .first()
        .and_then(|r| r.at(0))
        .and_then(SqlValue::as_str)
        .map(str::to_owned)
}

fn item_json(db: &dyn SqlBackend, key: &str) -> Value {
    let raw = text(db, &format!("SELECT data FROM items WHERE key = '{key}'")).expect("item row");
    serde_json::from_str(&raw).unwrap()
}

/// A local edit the way the app makes it: the triggers queue it for writing into Zotero.
fn edit_title(db: &dyn SqlBackend, key: &str, title: &str, modified: Option<&str>) {
    db.execute(
        "UPDATE items SET title = ?, data = json_set(data, '$.title', ?),
                date_modified = coalesce(?, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')) WHERE key = ?",
        &[
            SqlValue::Text(title.to_owned()),
            SqlValue::Text(title.to_owned()),
            modified
                .map(|m| SqlValue::Text(m.to_owned()))
                .unwrap_or(SqlValue::Null),
            SqlValue::Text(key.to_owned()),
        ],
    )
    .unwrap();
}

fn wait_for(what: &str, done: impl FnMut() -> bool) {
    wait_for_or_report(what, done, String::new);
}

/// `wait_for`, and on a timeout the panic message also carries `report()` (the state that never arrived).
fn wait_for_or_report(what: &str, mut done: impl FnMut() -> bool, report: impl FnOnce() -> String) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60) {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}\n{}", report());
}

/// What the sync knows about one item on both sides, for a timeout message.
fn sync_report(db: &dyn SqlBackend, z: &ZoteroDir, key: &str, status: String) -> String {
    let rows = |sql: &str| -> Vec<String> {
        db.query_rows(sql, &[SqlValue::Text(key.to_owned())])
            .unwrap_or_default()
            .iter()
            .map(|r| format!("{r:?}"))
            .collect()
    };
    let zotero: Vec<String> = z
        .query(
            "SELECT dateModified, clientDateModified, synced FROM items WHERE key = ?",
            &[SqlValue::Text(key.to_owned())],
        )
        .iter()
        .map(|r| format!("{r:?}"))
        .collect();
    format!(
        "status: {status}\nzotero title: {:?}\nzotero row: {zotero:?}\nzinc item: {:?}\nzinc outbox: {:?}\nzinc base: {:?}\nzinc conflicts: {:?}",
        z.title(key),
        rows("SELECT title, date_modified FROM items WHERE key = ?"),
        rows("SELECT seq, type, op, at FROM sync_outbox WHERE key = ?"),
        rows("SELECT date_modified FROM sync_base WHERE key = ?"),
        rows("SELECT resolved, remote, at FROM sync_conflicts WHERE key = ?"),
    )
}

#[test]
fn reading_brings_every_kind_of_zotero_object_in_and_writing_starts_off() {
    let fixture = TempLibraryFixture::empty("zotero-local-read").expect("fixture");
    let z = ZoteroDir::new("read");
    let (zdir, linked) = seed_zotero(&z);

    // nothing is in the library yet; the first Sync now reads it all
    let report = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(report.status.state, ZoteroLocalState::Closed);
    assert!(
        !report.status.write_enabled,
        "writing into Zotero starts off"
    );
    assert!(report.status.last_read_at.is_some());
    assert_eq!(report.status.last_error, None);
    assert_eq!(
        report.status.pending, 0,
        "reading queues nothing to write back"
    );
    assert!(report.conflicts.is_empty());

    let db = fixture.open_db().unwrap();
    // collections keep their nesting
    assert_eq!(
        text(
            &db,
            "SELECT parent_key FROM collections WHERE key = 'COLLSUB1'"
        )
        .as_deref(),
        Some("COLLTOP1")
    );
    assert_eq!(
        text(&db, "SELECT name FROM collections WHERE key = 'COLLTOP1'").as_deref(),
        Some("Parent")
    );
    // the article: fields, creators, tags (with their type), collection, relation
    let paper = item_json(&db, "PAPER001");
    assert_eq!(paper["title"], "Deep learning for radiology");
    assert_eq!(paper["itemType"], "journalArticle");
    assert_eq!(paper["creators"][0]["lastName"], "Smith");
    assert_eq!(paper["publicationTitle"], "J Test");
    assert_eq!(paper["extra"], "seeded in Zotero");
    assert_eq!(paper["collections"], json!(["COLLSUB1"]));
    assert_eq!(
        paper["relations"]["dc:relation"],
        "http://zotero.org/users/12345/items/BOOK0001"
    );
    assert_eq!(
        text(
            &db,
            "SELECT creators_summary FROM items WHERE key = 'PAPER001'"
        )
        .as_deref(),
        Some("Smith")
    );
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM item_tags WHERE item_key = 'PAPER001' AND tag = 'ml' AND type = 0"),
        1
    );
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM item_tags WHERE item_key = 'PAPER001' AND tag = 'auto-tag' AND type = 1"),
        1
    );
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM collection_items WHERE collection_key = 'COLLSUB1' AND item_key = 'PAPER001'"),
        1
    );
    // the book, the note under the article
    assert_eq!(
        text(&db, "SELECT item_type FROM items WHERE key = 'BOOK0001'").as_deref(),
        Some("book")
    );
    assert_eq!(
        text(&db, "SELECT parent_key FROM items WHERE key = 'NOTE0001'").as_deref(),
        Some("PAPER001")
    );
    assert!(item_json(&db, "NOTE0001")["note"]
        .as_str()
        .unwrap()
        .contains("a note from Zotero"));
    // attachments: the stored file is found in Zotero's storage folder, the linked file keeps its place
    let stored = text(
        &db,
        "SELECT path FROM attachments WHERE item_key = 'ATT00001'",
    )
    .expect("stored path");
    assert!(
        stored
            .replace('\\', "/")
            .ends_with("storage/ATT00001/paper.pdf"),
        "{stored}"
    );
    assert!(std::path::Path::new(&stored).exists());
    assert!(
        stored.starts_with(&zdir)
            || stored
                .replace('\\', "/")
                .starts_with(&zdir.replace('\\', "/"))
    );
    assert_eq!(
        text(
            &db,
            "SELECT link_mode FROM attachments WHERE item_key = 'LINK0001'"
        )
        .as_deref(),
        Some("linked_file")
    );
    assert_eq!(
        text(
            &db,
            "SELECT path FROM attachments WHERE item_key = 'LINK0001'"
        )
        .as_deref(),
        Some(linked.as_str())
    );
    // the annotation sits under its PDF in the reader's own shape
    assert_eq!(
        text(
            &db,
            "SELECT attachment_key FROM annotations WHERE key = 'ANNO0001'"
        )
        .as_deref(),
        Some("ATT00001")
    );
    assert_eq!(
        text(
            &db,
            "SELECT json_extract(data, '$.comment') FROM annotations WHERE key = 'ANNO0001'"
        )
        .as_deref(),
        Some("first thoughts")
    );
    assert_eq!(
        text(
            &db,
            "SELECT json_extract(data, '$.type') FROM annotations WHERE key = 'ANNO0001'"
        )
        .as_deref(),
        Some("highlight")
    );

    // reading again with nothing new changes nothing
    let again = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(again.status.pending, 0);
    assert!(again.conflicts.is_empty());
    assert_eq!(count(&db, "SELECT count(*) AS n FROM items"), 5);

    // a local edit waits: writing is off, Zotero is untouched
    edit_title(&db, "PAPER001", "Edited in Zinc", None);
    let waiting = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(waiting.status.pending, 1);
    assert!(!waiting.status.write_enabled);
    assert_eq!(
        z.title("PAPER001").as_deref(),
        Some("Deep learning for radiology")
    );
    assert_eq!(
        z.backups(),
        1,
        "the only backup is the one the test's own seeding made"
    );
}

#[test]
fn writing_needs_zotero_closed_makes_a_backup_and_looks_like_a_local_edit_to_zotero() {
    let fixture = TempLibraryFixture::empty("zotero-local-write").expect("fixture");
    let z = ZoteroDir::new("write");
    seed_zotero(&z);
    sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    let db = fixture.open_db().unwrap();
    let backups_before = z.backups();
    let version_before = z.query("SELECT version AS v FROM items WHERE key = 'PAPER001'", &[])[0]
        .get_i64("v")
        .unwrap();

    // Zotero is open: the edit is read-only knowledge here, nothing is written, no backup is made
    edit_title(&db, "PAPER001", "Edited in Zinc", None);
    sync(&fixture, &z, ZoteroLocalJob::SetWrite(true), open);
    let waiting = sync(&fixture, &z, ZoteroLocalJob::SyncNow, open);
    assert_eq!(waiting.status.state, ZoteroLocalState::Running);
    assert!(waiting.status.write_enabled);
    assert_eq!(
        waiting.status.pending, 1,
        "the change waits until Zotero closes"
    );
    assert_eq!(
        waiting.status.last_error, None,
        "an open Zotero is not an error"
    );
    assert_eq!(
        z.title("PAPER001").as_deref(),
        Some("Deep learning for radiology")
    );
    assert_eq!(z.backups(), backups_before);

    // Zotero is closed: the edit is written after a backup, as an ordinary local edit
    let done = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(done.status.pending, 0);
    assert_eq!(done.status.last_error, None);
    assert!(done.status.last_written_at.is_some());
    assert!(done.status.last_backup.is_some());
    assert_eq!(z.title("PAPER001").as_deref(), Some("Edited in Zinc"));
    assert!(
        z.backups() > backups_before,
        "a backup of zotero.sqlite came first"
    );
    let row = &z.query(
        "SELECT synced AS s, version AS v FROM items WHERE key = 'PAPER001'",
        &[],
    )[0];
    assert_eq!(
        row.get_i64("s"),
        Some(0),
        "Zotero sees an unsynced local change"
    );
    assert_eq!(
        row.get_i64("v"),
        Some(version_before),
        "the sync version is left to Zotero"
    );

    // the same data comes back as no change at all
    let calm = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert!(calm.conflicts.is_empty());
    assert_eq!(calm.status.pending, 0);

    // new things made here arrive in Zotero: a collection, an item in it with tag, note and a file
    let own = fixture.dir.join("own-files");
    fs::create_dir_all(&own).unwrap();
    let pdf = own.join("mine.pdf");
    fs::write(&pdf, b"%PDF-1.4 made here").unwrap();
    db.execute(
        "INSERT INTO collections(key, name, parent_key, library_id) VALUES('LOCALCOL', 'Made here', NULL, 1)",
        &[],
    )
    .unwrap();
    for (key, item_type, parent, data) in [
        (
            "LOCALPAP",
            "journalArticle",
            None,
            json!({ "title": "Written from Zinc" }),
        ),
        (
            "LOCALNOT",
            "note",
            Some("LOCALPAP"),
            json!({ "note": "<p>note made here</p>" }),
        ),
        (
            "LOCALATT",
            "attachment",
            Some("LOCALPAP"),
            json!({ "linkMode": "imported_file", "contentType": "application/pdf", "title": "mine.pdf" }),
        ),
    ] {
        let mut data = data;
        data["key"] = json!(key);
        data["itemType"] = json!(item_type);
        data["dateAdded"] = json!("2026-06-01T10:00:00Z");
        data["dateModified"] = json!("2026-06-01T10:00:00Z");
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, library_id)
             VALUES(?, ?, ?, ?, ?, '2026-06-01T10:00:00Z', '2026-06-01T10:00:00Z', 1)",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(item_type.to_owned()),
                parent.map(|p| SqlValue::Text(p.to_owned())).unwrap_or(SqlValue::Null),
                SqlValue::Text(data["title"].as_str().unwrap_or("").to_owned()),
                SqlValue::Text(data.to_string()),
            ],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('LOCALATT', 'imported_file', 'application/pdf', ?)",
        &[SqlValue::Text(pdf.to_string_lossy().into_owned())],
    )
    .unwrap();
    db.execute(
        "INSERT INTO item_tags(item_key, tag, type) VALUES('LOCALPAP', 'from-zinc', 0)",
        &[],
    )
    .unwrap();
    db.execute(
        "INSERT INTO collection_items(collection_key, item_key) VALUES('LOCALCOL', 'LOCALPAP')",
        &[],
    )
    .unwrap();

    let pushed = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(pushed.status.pending, 0, "{:?}", pushed.status.last_error);
    assert_eq!(pushed.status.last_error, None);
    assert_eq!(z.title("LOCALPAP").as_deref(), Some("Written from Zinc"));
    assert_eq!(
        z.count(
            "SELECT count(*) AS n FROM collections WHERE key = ?",
            "LOCALCOL"
        ),
        1
    );
    assert_eq!(
        z.count(
            "SELECT count(*) AS n FROM collectionItems ci JOIN items i ON i.itemID = ci.itemID WHERE i.key = ?",
            "LOCALPAP"
        ),
        1
    );
    assert_eq!(
        z.count(
            "SELECT count(*) AS n FROM itemTags it JOIN tags t ON t.tagID = it.tagID JOIN items i ON i.itemID = it.itemID WHERE i.key = ? AND t.name = 'from-zinc'",
            "LOCALPAP"
        ),
        1
    );
    assert_eq!(z.count("SELECT count(*) AS n FROM itemNotes n JOIN items i ON i.itemID = n.itemID WHERE i.key = ?", "LOCALNOT"), 1);
    // the file moved into Zotero's storage, and Zinc now points there
    assert!(z.dir.join("storage/LOCALATT/mine.pdf").exists());
    let new_path = text(
        &db,
        "SELECT path FROM attachments WHERE item_key = 'LOCALATT'",
    )
    .unwrap();
    assert!(
        new_path
            .replace('\\', "/")
            .ends_with("storage/LOCALATT/mine.pdf"),
        "{new_path}"
    );
}

#[test]
fn an_item_type_change_made_here_reaches_zotero_and_comes_back_quietly() {
    let fixture = TempLibraryFixture::empty("zotero-local-type").expect("fixture");
    let z = ZoteroDir::new("type");
    seed_zotero(&z);
    sync(&fixture, &z, ZoteroLocalJob::SetWrite(true), closed);
    let db = fixture.open_db().unwrap();
    assert_eq!(z.type_name("PAPER001").as_deref(), Some("journalArticle"));

    // journal article -> book: the item type changes in the row and in its data
    db.execute(
        "UPDATE items SET item_type = 'book', data = json_remove(json_set(data, '$.itemType', 'book'), '$.publicationTitle'),
                date_modified = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE key = 'PAPER001'",
        &[],
    )
    .unwrap();
    let done = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(done.status.last_error, None);
    assert_eq!(done.status.pending, 0);
    assert_eq!(z.type_name("PAPER001").as_deref(), Some("book"));
    assert_eq!(
        z.title("PAPER001").as_deref(),
        Some("Deep learning for radiology")
    );

    let calm = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert!(calm.conflicts.is_empty(), "{:?}", calm.conflicts);
    assert_eq!(
        text(&db, "SELECT item_type FROM items WHERE key = 'PAPER001'").as_deref(),
        Some("book")
    );

    // and the other direction: Zotero turns the book into a document
    let mut data = paper_data("Deep learning for radiology", None);
    data["itemType"] = json!("document");
    data["dateModified"] = json!("2098-01-01T00:00:00Z");
    data.as_object_mut().unwrap().remove("publicationTitle");
    z.zotero_saves(vec![upsert(EntityType::Item, "PAPER001", data, None)]);
    let after = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(after.status.last_error, None);
    assert_eq!(
        text(&db, "SELECT item_type FROM items WHERE key = 'PAPER001'").as_deref(),
        Some("document")
    );
}

#[test]
fn deletions_go_both_ways_and_a_linked_file_is_never_deleted() {
    let fixture = TempLibraryFixture::empty("zotero-local-delete").expect("fixture");
    let z = ZoteroDir::new("delete");
    let (_zdir, linked) = seed_zotero(&z);
    sync(&fixture, &z, ZoteroLocalJob::SetWrite(true), closed);
    let db = fixture.open_db().unwrap();
    assert!(z.has_item("BOOK0001") && z.has_item("LINK0001") && z.has_item("ATT00001"));

    // erased here: the book, the linked attachment, the stored attachment (and its annotation), a collection
    db.execute(
        "DELETE FROM items WHERE key IN ('BOOK0001', 'LINK0001', 'ATT00001')",
        &[],
    )
    .unwrap();
    db.execute("DELETE FROM collections WHERE key = 'COLLSUB1'", &[])
        .unwrap();
    let done = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(done.status.last_error, None);
    assert_eq!(done.status.pending, 0);
    for key in ["BOOK0001", "LINK0001", "ATT00001", "ANNO0001"] {
        assert!(!z.has_item(key), "{key} is gone from Zotero");
    }
    assert_eq!(
        z.count(
            "SELECT count(*) AS n FROM collections WHERE key = ?",
            "COLLSUB1"
        ),
        0
    );
    assert!(
        z.has_item("PAPER001") && z.has_item("NOTE0001"),
        "the rest stays"
    );
    assert_eq!(
        z.count(
            "SELECT count(*) AS n FROM syncDeleteLog WHERE key = ?",
            "BOOK0001"
        ),
        1,
        "Zotero's own sync will learn about the erase"
    );
    assert!(
        !z.dir.join("storage/ATT00001").exists(),
        "the stored file's folder goes with its attachment"
    );
    assert!(
        std::path::Path::new(&linked).exists(),
        "a linked file stays where the user keeps it"
    );

    // erased in Zotero: the note and the article's other attachment
    z.exec(
        "DELETE FROM items WHERE key = 'NOTE0001';
         INSERT INTO syncDeleteLog (syncObjectTypeID, libraryID, key, dateDeleted) VALUES (3, 1, 'NOTE0001', datetime('now'));",
    );
    let after = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(after.status.last_error, None);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM items WHERE key = 'NOTE0001'"
        ),
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM items WHERE key = 'PAPER001'"
        ),
        1
    );
    assert_eq!(
        after.status.pending, 0,
        "an erase read from Zotero is not sent back"
    );
}

#[test]
fn the_newer_change_wins_a_conflict_and_the_other_version_is_listed() {
    let fixture = TempLibraryFixture::empty("zotero-local-conflict").expect("fixture");
    let z = ZoteroDir::new("conflict");
    seed_zotero(&z);
    sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    let db = fixture.open_db().unwrap();

    // the article is edited here with a LATER time than Zotero's edit; the book with an EARLIER one
    edit_title(
        &db,
        "PAPER001",
        "Article edited here",
        Some("2031-01-01T00:00:00Z"),
    );
    edit_title(
        &db,
        "BOOK0001",
        "Book edited here",
        Some("2020-01-01T00:00:00Z"),
    );
    let mut article = paper_data("Article edited in Zotero", None);
    article["dateModified"] = json!("2030-01-01T00:00:00Z");
    z.zotero_saves(vec![
        upsert(EntityType::Item, "PAPER001", article, None),
        upsert(
            EntityType::Item,
            "BOOK0001",
            json!({ "itemType": "book", "title": "Book edited in Zotero", "dateModified": "2030-01-01T00:00:00Z" }),
            None,
        ),
    ]);

    let report = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(report.status.conflicts, 2);
    assert_eq!(report.conflicts.len(), 2);
    let article_conflict = report
        .conflicts
        .iter()
        .find(|c| c.key == "PAPER001")
        .expect("article conflict");
    let book_conflict = report
        .conflicts
        .iter()
        .find(|c| c.key == "BOOK0001")
        .expect("book conflict");
    assert!(
        !article_conflict.kept_zotero,
        "the later change here is kept"
    );
    assert!(book_conflict.kept_zotero, "Zotero's later change is kept");
    assert_eq!(article_conflict.kind, "item");
    assert_eq!(
        text(&db, "SELECT title FROM items WHERE key = 'PAPER001'").as_deref(),
        Some("Article edited here")
    );
    assert_eq!(
        text(&db, "SELECT title FROM items WHERE key = 'BOOK0001'").as_deref(),
        Some("Book edited in Zotero")
    );
    // the article's kept edit still waits to be written; the book's lost edit does not
    assert_eq!(report.status.pending, 1);
    // reading the same state again does not list the conflicts twice
    let again = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(again.conflicts.len(), 2);
    assert_eq!(again.status.pending, 1);
}

#[test]
fn a_failed_write_rolls_everything_back_pauses_and_sync_now_retries() {
    let fixture = TempLibraryFixture::empty("zotero-local-rollback").expect("fixture");
    let z = ZoteroDir::new("rollback");
    seed_zotero(&z);
    sync(&fixture, &z, ZoteroLocalJob::SetWrite(true), closed);
    let db = fixture.open_db().unwrap();

    // Zotero's database refuses one tag name; the other edit alone would have been fine
    z.exec(
        "CREATE TRIGGER refuse_tag BEFORE INSERT ON tags WHEN NEW.name = 'refused-tag'
         BEGIN SELECT RAISE(ABORT, 'refused-tag is not allowed'); END;",
    );
    edit_title(&db, "BOOK0001", "Fine edit", None);
    db.execute(
        "INSERT INTO item_tags(item_key, tag, type) VALUES('PAPER001', 'refused-tag', 0)",
        &[],
    )
    .unwrap();

    let failed = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    let error = failed
        .status
        .last_error
        .clone()
        .expect("the error is shown");
    assert!(error.contains("refused-tag"), "{error}");
    assert_eq!(failed.status.pending, 2, "both edits stay queued");
    assert_eq!(
        z.title("BOOK0001").as_deref(),
        Some("A book about learning"),
        "the whole write was rolled back, including the edit that was fine"
    );
    assert_eq!(
        z.count(
            "SELECT count(*) AS n FROM tags WHERE name = ? ",
            "refused-tag"
        ),
        0
    );
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM item_tags WHERE item_key = 'PAPER001' AND tag = 'refused-tag'"),
        1,
        "nothing is lost on this side"
    );

    // the sync is paused: reading goes on, writing does not retry by itself
    let status = sync(&fixture, &z, ZoteroLocalJob::Status, closed).status;
    assert_eq!(status.pending, 2);

    // the cause goes away; Sync now is the retry
    z.exec("DROP TRIGGER refuse_tag;");
    let healed = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(healed.status.last_error, None);
    assert_eq!(healed.status.pending, 0);
    assert_eq!(z.title("BOOK0001").as_deref(), Some("Fine edit"));
    assert_eq!(
        z.count(
            "SELECT count(*) AS n FROM tags WHERE name = ? ",
            "refused-tag"
        ),
        1
    );
}

#[test]
fn group_libraries_stay_out_of_zotero_and_a_read_only_group_is_never_written() {
    let fixture = TempLibraryFixture::empty("zotero-local-groups").expect("fixture");
    let z = ZoteroDir::new("groups");
    seed_zotero(&z);
    sync(&fixture, &z, ZoteroLocalJob::SetWrite(true), closed);
    let db = fixture.open_db().unwrap();
    let group = upsert_group_library(
        &db,
        &GroupInfo {
            group_id: 77,
            name: "Read-only group".to_owned(),
            editable: false,
            files_editable: false,
            version: 1,
        },
    )
    .unwrap()
    .id;
    db.execute(
        "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id)
         VALUES('GROUPIT1', 'journalArticle', 'Only in the group', '{\"key\":\"GROUPIT1\",\"itemType\":\"journalArticle\",\"title\":\"Only in the group\"}',
                '2026-06-01T10:00:00Z', '2026-06-01T10:00:00Z', ?)",
        &[SqlValue::Integer(group)],
    )
    .unwrap();
    edit_title(&db, "PAPER001", "My Library edit", None);

    let done = sync(&fixture, &z, ZoteroLocalJob::SyncNow, closed);
    assert_eq!(done.status.last_error, None);
    assert_eq!(done.status.pending, 0, "My Library is fully written");
    assert_eq!(z.title("PAPER001").as_deref(), Some("My Library edit"));
    assert!(
        !z.has_item("GROUPIT1"),
        "nothing of a group goes into the local Zotero library"
    );
    assert_eq!(
        count(
            &db,
            &format!("SELECT count(*) AS n FROM sync_outbox WHERE library_id = {group}")
        ),
        1,
        "the group's change is still only here"
    );
    // Zotero's own objects are never pulled into the group, and the group item is untouched
    assert_eq!(
        text(&db, "SELECT title FROM items WHERE key = 'GROUPIT1'").as_deref(),
        Some("Only in the group")
    );
    assert_eq!(
        count(
            &db,
            &format!("SELECT count(*) AS n FROM items WHERE library_id = {group}")
        ),
        1
    );
}

#[test]
fn zotero_folders_are_found_and_checked_in_plain_words() {
    let z = ZoteroDir::new("folders");
    let none = ZoteroDir::new("not-a-library");
    fs::remove_file(none.dir.join("zotero.sqlite")).unwrap();

    // "Validate": a real library and a folder without one
    let good = check_zotero_folder(&z.path());
    assert!(good.has_database && good.readable, "{good:?}");
    assert!(
        good.summary.starts_with("Zotero library: "),
        "{}",
        good.summary
    );
    assert!(good.details.as_deref().unwrap_or("").contains("collection"));
    let empty = check_zotero_folder(&none.path());
    assert!(!empty.has_database && !empty.readable);
    assert_eq!(
        empty.summary,
        "No Zotero library (zotero.sqlite) in this folder."
    );

    // "Find Zotero" always lists the folder chosen before, marked as the one in use
    let nowhere = std::env::temp_dir().join(format!("zn-zotero-local-nowhere-{}", std::process::id()));
    let home = Some(nowhere.to_string_lossy().into_owned());
    let profiles = Some(nowhere.join("profiles").to_string_lossy().into_owned());
    let located = locate_zotero_folders_under(
        Some(z.path()),
        &z.path(),
        Some(closed),
        home.clone(),
        profiles.clone(),
    );
    assert!(!located.running);
    let mine = located
        .candidates
        .iter()
        .find(|c| {
            c.dir.replace('\\', "/").to_lowercase() == z.path().replace('\\', "/").to_lowercase()
        })
        .expect("the chosen folder is listed");
    assert!(mine.in_use && mine.has_database);
    let busy = locate_zotero_folders_under(None, "", Some(open), home, profiles);
    assert!(busy.running);
    assert!(busy.candidates.is_empty(), "nothing is found where there is nothing");
}

#[gpui::test]
fn the_app_reads_on_start_writes_after_edits_and_remembers_its_settings(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("zotero-local-app").expect("fixture");
    let z = ZoteroDir::new("app");
    seed_zotero(&z);
    let db_path = fixture.db_path_str().unwrap().to_owned();
    let zdir = z.path();

    crate::run_test_app_with_fixture(cx, fixture, move |fixture, cx| {
        let app = AppState::open(Some(db_path.clone()), false).expect("open library");
        let state = cx.new(|_| app);
        let poll = |cx: &mut gpui::App| {
            state.update(cx, |app, cx| app.poll_zotero_local_sync(cx));
        };

        // nothing runs until the person turns it on
        let view = state.read(cx).zotero_local_view();
        assert!(view.supported && !view.on);
        assert_eq!(view.status.state, ZoteroLocalState::Off);

        // the folder is chosen (and saved with the library's settings)
        state.update(cx, |app, cx| {
            app.set_zotero_running_probe(closed);
            app.zotero_local_use_folder(Some(zdir.clone()), cx);
        });
        let view = state.read(cx).zotero_local_view();
        assert_eq!(view.folder_source, ZoteroFolderSource::Chosen);
        assert_eq!(view.data_dir, zdir);
        assert!(view.folder_found);
        let (saved_dir, source) = zn_ui_state::zotero_local_dir_in_use(Some(&db_path));
        assert_eq!(
            (saved_dir, source),
            (zdir.clone(), ZoteroFolderSource::Chosen)
        );

        // a folder without a Zotero library is refused
        state.update(cx, |app, cx| {
            app.zotero_local_use_folder(Some(fixture.dir.to_string_lossy().into_owned()), cx)
        });
        assert_eq!(
            state.read(cx).zotero_local_view().data_dir,
            zdir,
            "the folder in use did not change"
        );

        // the switch warns first, and an old permission to write does not come back with it
        state.update(cx, |app, cx| {
            app.db().execute("INSERT OR REPLACE INTO sync_state(name, value) VALUES('enabled', '1')", &[]).unwrap();
            app.switch_zotero_local_sync(true, cx);
            assert!(matches!(app.open_dialog, Some(ActiveDialog::ConfirmFirstSync(SyncPartner::LocalZotero))));
            assert!(!app.zotero_local_view().on, "nothing starts before the answer");
            assert!(app.first_sync_warning(SyncPartner::LocalZotero).contains(&zdir), "it names the folder to copy");
        });

        // turn it on: Zotero's library is read right away
        state.update(cx, |app, cx| app.accept_first_sync(SyncPartner::LocalZotero, cx));
        assert!(state.read(cx).zotero_local_view().on);
        wait_for("the first read", || {
            poll(cx);
            state
                .read(cx)
                .zotero_local_view()
                .status
                .last_read_at
                .is_some()
        });
        let view = state.read(cx).zotero_local_view();
        assert_eq!(view.status.state, ZoteroLocalState::Closed);
        assert_eq!(view.status.last_error, None);
        assert!(!view.status.write_enabled);
        let db = fixture.open_db().unwrap();
        assert_eq!(count(&db, "SELECT count(*) AS n FROM items WHERE key IN ('PAPER001', 'BOOK0001', 'NOTE0001', 'ATT00001', 'LINK0001')"), 5);
        assert_eq!(
            state
                .read(cx)
                .db()
                .query_rows("SELECT value FROM sync_state WHERE name = 'mode'", &[])
                .unwrap()[0]
                .get_str("value"),
            Some("zotero-local")
        );

        // the switch is remembered: another start of the app is already syncing
        let second = AppState::open(Some(db_path.clone()), false).expect("reopen library");
        assert!(second.zotero_local_view().on);
        assert!(!second.zotero_local_view().status.write_enabled);
        drop(second);

        // a local edit waits while writing is off
        edit_title(&db, "PAPER001", "Edited in Zinc", None);
        wait_for("the queue to show the edit", || {
            poll(cx);
            state.read(cx).zotero_local_view().status.pending == 1
        });
        assert_eq!(
            z.title("PAPER001").as_deref(),
            Some("Deep learning for radiology")
        );

        // writing on: the waiting edit is written without anything else being pressed
        state.update(cx, |app, cx| app.set_zotero_local_write(true, cx));
        wait_for("the edit to reach Zotero", || {
            poll(cx);
            let status = state.read(cx).zotero_local_view().status;
            status.pending == 0 && status.last_written_at.is_some()
        });
        assert_eq!(z.title("PAPER001").as_deref(), Some("Edited in Zinc"));
        assert!(state.read(cx).zotero_local_view().status.write_enabled);

        // after changes: a later edit goes out by itself, and no message says so each time
        state.update(cx, |app, _| app.toasts.clear());
        edit_title(&db, "PAPER001", "Edited again", Some("2030-01-01T00:00:00Z"));
        let last_status = std::cell::RefCell::new(String::new());
        wait_for_or_report(
            "the second edit to reach Zotero",
            || {
                poll(cx);
                let status = state.read(cx).zotero_local_view().status;
                *last_status.borrow_mut() = format!("{status:?}");
                z.title("PAPER001").as_deref() == Some("Edited again")
                    && status.pending == 0
                    && !status.busy
            },
            || sync_report(&db, &z, "PAPER001", last_status.borrow().clone()),
        );

        // Zotero's own change arrives by itself as well and the lists reload
        let mut article = paper_data("Changed inside Zotero", None);
        article["dateModified"] = json!("2099-01-01T00:00:00Z");
        let brought_in = state.read(cx).zotero_local_view().status.changes_brought_in;
        z.zotero_saves(vec![upsert(EntityType::Item, "PAPER001", article, None)]);
        wait_for("Zotero's change to arrive", || {
            poll(cx);
            let status = state.read(cx).zotero_local_view().status;
            status.changes_brought_in > brought_in && !status.busy
        });
        assert_eq!(
            text(&db, "SELECT title FROM items WHERE key = 'PAPER001'").as_deref(),
            Some("Changed inside Zotero")
        );
        let shown: Vec<_> = state.read(cx).toasts.iter().map(|t| t.title.to_string()).collect();
        assert!(shown.is_empty(), "a sync in the background shows messages: {shown:?}");

        // the top bar's Sync now runs the same sync and reports when it is done
        state.update(cx, |app, cx| app.run_menu_action(MenuAction::SyncNow, cx));
        wait_for("Sync now to finish", || {
            poll(cx);
            let app = state.read(cx);
            !app.zotero_local_view().status.busy && matches!(app.sync_status, SyncState::Synced(_))
        });
        assert_eq!(state.read(cx).toasts.len(), 1, "Sync now gets an answer");

        // turning it off stops the sync and is remembered
        state.update(cx, |app, cx| app.set_zotero_local_sync(false, cx));
        let view = state.read(cx).zotero_local_view();
        assert!(!view.on);
        assert_eq!(view.status.state, ZoteroLocalState::Off);
        assert_eq!(
            state
                .read(cx)
                .db()
                .query_rows("SELECT value FROM sync_state WHERE name = 'mode'", &[])
                .unwrap()[0]
                .get_str("value"),
            Some("off")
        );
        let third = AppState::open(Some(db_path.clone()), false).expect("reopen library");
        assert!(!third.zotero_local_view().on);
        assert_eq!(
            third.zotero_local_view().status.state,
            ZoteroLocalState::Off
        );
    });
}

#[gpui::test]
fn the_demo_library_has_nothing_to_sync_into(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("zotero-local-demo").expect("fixture");
    crate::run_test_app_with_fixture(cx, fixture, move |_fixture, cx| {
        let app = AppState::open(None, true).expect("open the demo library");
        let state = cx.new(|_| app);
        state.update(cx, |app, cx| app.set_zotero_local_sync(true, cx));
        let view = state.read(cx).zotero_local_view();
        assert!(!view.supported);
        assert!(
            !view.on,
            "the switch cannot be turned on without a library file"
        );
        assert_eq!(view.status.state, ZoteroLocalState::Off);
    });
}
