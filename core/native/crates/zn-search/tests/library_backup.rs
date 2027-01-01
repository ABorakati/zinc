//! Backups of made-up libraries with everything a library can hold, and what comes back from them.
#![cfg(not(target_arch = "wasm32"))]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use zn_base::traits::SqlBackend;
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::files::storage::NativeFs;
use zn_db::library_backup::{
    Content, files_are_read, has_files_to_read, library_from_text_files, write_backup, write_backup_as_text_files,
};
use zn_search::extract::service::{ExtractOptions, extract_fulltext_with};
use zn_search::search::fts::{SearchOpts, rebuild_search_index, search_items};
use zn_search::search::repair::{Repair, repair};
use zn_search::searches::store::SystemClock;

const PAPERS: usize = 120;
const WORDS: [&str; 14] = [
    "quokka", "wombat", "numbat", "bilby", "echidna", "lattice", "tweezer", "Rydberg", "Überlagerung", "décohérence",
    "原子", "冷却", "ذرات", "superfluid",
];

/// The same numbers in every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn text(&mut self, words: usize) -> String {
        (0..words).map(|_| WORDS[self.roll(WORDS.len())]).collect::<Vec<_>>().join(" ")
    }
}

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("zn-backup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("papers")).unwrap();
        // Attachments below this folder are saved with a relative path.
        let config = serde_json::json!({ "baseDir": dir.join("papers").to_string_lossy() });
        std::fs::write(dir.join("zotero-next.config.json"), config.to_string()).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }

    fn base(&self) -> String {
        self.path("papers")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Lets the check of the index run through, or stops it after some pauses.
struct Program(Cell<usize>);

impl Repair for Program {
    type Writing = ();
    fn begin_write(&self) {}
    fn pause(&self, _: Duration) -> bool {
        let left = self.0.get();
        self.0.set(left.saturating_sub(1));
        left > 0
    }
}

fn read_file(db: &RusqliteBackend, home: &Home, key: &str) {
    extract_fulltext_with(db, &NativeFs, &SystemClock, Some(&home.base()), key, ExtractOptions::default()).unwrap();
}

/// Papers in the own library and in a group, in the trash and changed since the last sync, with
/// tags, notes, annotations, collections, links between them and files of every kind.
fn made_up_library(home: &Home) -> RusqliteBackend {
    let db = RusqliteBackend::open_library(&home.path("library.sqlite")).unwrap();
    let dice = &mut Dice(0x2027_0101);
    let run = |sql: &str| db.execute_batch(sql).unwrap_or_else(|e| panic!("{e}: {sql}"));
    run("INSERT INTO libraries(id, type, group_id, name) VALUES(2, 'group', 77, 'A group');
         INSERT INTO collections(key, name) VALUES('COLL0000', 'Top');
         INSERT INTO collections(key, name, parent_key) VALUES('COLL0001', 'Below', 'COLL0000');
         INSERT INTO collections(key, name, library_id) VALUES('COLL0002', 'In the group', 2);
         INSERT INTO saved_searches(key, name, conditions, options, date_modified) VALUES('SEARCH01', 'Recent', '[]', '{}', '2026');
         INSERT INTO sync_state(name, value) VALUES('web_library_version', '7'), ('mode', 'zotero-org')");
    for n in 0..PAPERS {
        let (library, trashed) = (1 + usize::from(n % 5 == 0), usize::from(n % 11 == 3));
        let title = format!("{} number{n}", dice.text(4));
        let data = serde_json::json!({
            "title": title, "abstractNote": dice.text(20), "DOI": format!("10.1000/{n}"),
            "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": dice.text(1) }],
        });
        run(&format!(
            "INSERT INTO items(key, item_type, title, data, date_added, date_modified, library_id, deleted, version)
               VALUES('PAPER{n:03}', 'journalArticle', '{title}', '{data}', '2026', '2026', {library}, {trashed}, {n});
             INSERT INTO collection_items(collection_key, item_key) VALUES('COLL000{}', 'PAPER{n:03}');
             INSERT INTO item_tags(item_key, tag, type) VALUES('PAPER{n:03}', '{} tag', {});
             INSERT INTO items(key, item_type, parent_key, data, date_added, date_modified, library_id)
               VALUES('NOTE0{n:03}', 'note', 'PAPER{n:03}', '{{\"note\":\"<p>{}</p>\"}}', '2026', '2026', {library});",
            if library == 2 { 2 } else { n % 2 }, dice.text(1), n % 2, dice.text(8),
        ));
        for file in 0..n % 4 {
            let key = format!("FILE{file}{n:03}");
            std::fs::write(home.0.join(format!("papers/{key}.txt")), format!("{} only{key}", dice.text(300))).unwrap();
            let path = if n % 3 == 0 { format!("attachments:{key}.txt") } else { home.path(&format!("papers/{key}.txt")) };
            run(&format!(
                "INSERT INTO items(key, item_type, parent_key, data, date_added, date_modified, library_id)
                   VALUES('{key}', 'attachment', 'PAPER{n:03}', '{{}}', '2026', '2026', {library});
                 INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('{key}', 'linked_file', 'text/plain', '{path}');
                 INSERT INTO annotations(key, attachment_key, data, date_modified)
                   VALUES('ANNO{file}{n:03}', '{key}', '{{\"comment\":\"{}\"}}', '2026');",
                dice.text(5),
            ));
            read_file(&db, home, &key);
            match n % 10 {
                2 => run(&format!("UPDATE fulltext SET source = 'ocr', content = 'recognised{key}' WHERE attachment_key = '{key}'")),
                3 => std::fs::remove_file(home.0.join(format!("papers/{key}.txt"))).unwrap(),
                5 => run(&format!("UPDATE fulltext SET source = 'zotero-cache' WHERE attachment_key = '{key}'")),
                6 => run(&format!("UPDATE items SET deleted = 1 WHERE key = '{key}'")),
                _ => {}
            }
        }
    }
    // Everything so far is synced; what follows still has to be sent. Erased papers leave gaps.
    run("DELETE FROM sync_outbox;
         INSERT INTO websync_versions(type, key, version) SELECT 'item', key, 7 FROM items;
         UPDATE items SET title = 'changed since', data = json_set(data, '$.title', 'changed since') WHERE key = 'PAPER007';
         INSERT INTO item_tags(item_key, tag) VALUES('PAPER008', 'new tag');
         DELETE FROM items WHERE key IN ('PAPER010', 'PAPER050', 'PAPER051');
         DELETE FROM change_log WHERE seq > (SELECT max(seq) - 3 FROM change_log)");
    rebuild_search_index(&db).unwrap();
    db
}

fn rows(db: &dyn SqlBackend, sql: &str) -> Vec<String> {
    db.query_rows(sql, &[]).unwrap().iter().map(|r| r.get_str("v").unwrap_or("NULL").to_owned()).collect()
}

/// Every row of every table, also of the search indexes. Only what says when or how far Zinc
/// worked on something may differ.
fn everything(db: &dyn SqlBackend) -> BTreeMap<String, Vec<String>> {
    let tables = rows(
        db,
        "SELECT name AS v FROM pragma_table_list WHERE schema = 'main' AND type IN ('table', 'virtual')
           AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'tag_trigram%'",
    );
    tables
        .into_iter()
        .map(|table| {
            let left_out = match table.as_str() {
                "fulltext" => "'indexed_at', 'source'",
                _ => "''",
            };
            let columns = rows(db, &format!("SELECT 'quote(\"' || name || '\")' AS v FROM pragma_table_info('{table}') WHERE name NOT IN ({left_out})"));
            let of_restore = match table.as_str() {
                "meta" => "WHERE name <> 'search_index_checked'",
                // Reading a file is noted here, also when it is read again.
                "change_log" => "WHERE kind <> 'index'",
                // A restored library does not sync by itself.
                "sync_state" => "WHERE name <> 'mode'",
                _ => "",
            };
            let rowid = if ["items", "search", "quick_search", "quick_all"].contains(&table.as_str()) { "rowid || '|' || " } else { "" };
            let mut found = rows(db, &format!("SELECT {rowid}{} AS v FROM \"{table}\" {of_restore}", columns.join(" || '|' || ")));
            found.sort();
            (table, found)
        })
        .collect()
}

/// What each word and each text that is in one place only finds, with the place of every hit.
fn all_searches(db: &RusqliteBackend) -> Vec<(String, Vec<String>)> {
    let only_once = rows(db, "SELECT 'only' || item_key AS v FROM attachments UNION ALL SELECT 'recognised' || item_key FROM attachments");
    let words = WORDS.iter().map(|w| (*w).to_owned()).chain(only_once);
    words
        .map(|word| {
            let found = search_items(db, &word, SearchOpts { limit: Some(1000), ..Default::default() }).unwrap();
            let hits = found.hits.iter().map(|hit| format!("{} {:?}", hit.key, hit.matched_in)).collect();
            (word, hits)
        })
        .collect()
}

/// What Zinc does in the background after it opened a restored library.
fn finish_in_background(db: &RusqliteBackend, home: &Home) {
    assert!(repair(db, &Program(Cell::new(usize::MAX))).unwrap().finished);
    let missing = rows(
        db,
        "SELECT a.item_key AS v FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE i.deleted = 0 AND NOT EXISTS (SELECT 1 FROM fulltext f WHERE f.attachment_key = a.item_key) ORDER BY 1",
    );
    for key in missing {
        read_file(db, home, &key);
    }
    files_are_read(db).unwrap();
}

fn assert_same(restored: &RusqliteBackend, before: &BTreeMap<String, Vec<String>>) {
    let after = everything(restored);
    assert_eq!(after.keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>());
    for (table, rows) in before {
        for (now, then) in after[table].iter().zip(rows) {
            assert!(now == then, "{table}:\n{now}\n{then}");
        }
        assert_eq!(after[table].len(), rows.len(), "{table}");
    }
    assert_eq!(rows(restored, "SELECT integrity_check AS v FROM pragma_integrity_check"), ["ok"]);
    assert!(rows(restored, "SELECT \"table\" AS v FROM pragma_foreign_key_check").is_empty());
}

#[test]
fn a_restored_library_holds_and_finds_the_same() {
    let home = Home::new("same");
    let db = made_up_library(&home);
    let library = home.path("library.sqlite");
    let (before, searches) = (everything(&db), all_searches(&db));
    for table in ["fulltext", "annotations", "sync_outbox", "sync_pristine", "websync_versions", "change_log", "search", "quick_all"] {
        assert!(!before[table].is_empty(), "the made-up library has no {table}");
    }

    for (content, text_files) in [(Content::Everything, false), (Content::WithoutCacheData, false), (Content::WithoutCacheData, true)] {
        let out = home.path("backup.sqlite");
        if text_files {
            write_backup_as_text_files(&library, &home.0.join("text")).unwrap();
            library_from_text_files(&home.0.join("text"), Path::new(&out)).unwrap();
        } else {
            write_backup(&library, Path::new(&out), content).unwrap();
        }
        if content == Content::WithoutCacheData {
            let copy = RusqliteBackend::open_readonly(&out).unwrap();
            let kept = rows(&copy, "SELECT attachment_key AS v FROM fulltext ORDER BY 1");
            let not_read_again = rows(&db, "SELECT attachment_key AS v FROM fulltext WHERE CAST(substr(attachment_key, 6) AS INTEGER) % 10 IN (2, 3, 6) ORDER BY 1");
            assert!(!kept.is_empty());
            assert_eq!(kept, not_read_again);
            // No number is given out twice, also when the last entries were deleted.
            let counters = "SELECT name || seq AS v FROM sqlite_sequence ORDER BY 1";
            assert_eq!(rows(&copy, counters), rows(&db, counters));
        }
        // Closed and opened again in between, as when Zinc is quit before it has finished.
        drop(RusqliteBackend::open_library(&out).unwrap());
        let restored = RusqliteBackend::open_library(&out).unwrap();
        assert_eq!(has_files_to_read(&restored).unwrap(), content == Content::WithoutCacheData);
        repair(&restored, &Program(Cell::new(1))).unwrap();
        drop(restored);
        let restored = RusqliteBackend::open_library(&out).unwrap();
        finish_in_background(&restored, &home);
        assert_same(&restored, &before);
        assert_eq!(rows(&restored, "SELECT value AS v FROM sync_state WHERE name = 'mode'"), ["off"]);
        assert_eq!(all_searches(&restored), searches);

        // The indexes follow changes again.
        restored.execute_batch("UPDATE items SET title = 'pangolin' WHERE key = 'PAPER001'").unwrap();
        assert_eq!(rows(&restored, "SELECT i.key AS v FROM quick_search q JOIN items i ON i.rowid = q.rowid WHERE quick_search MATCH 'pangolin'"), ["PAPER001"]);
        assert!(rows(&restored, "SELECT key AS v FROM sync_outbox").contains(&"PAPER001".to_owned()));
        drop(restored);
        std::fs::remove_file(&out).unwrap();
    }
    assert_same(&db, &before);
    assert_eq!(rows(&db, "SELECT value AS v FROM sync_state WHERE name = 'mode'"), ["zotero-org"]);
}

/// Stops the thread that writes, also when a check fails.
struct StopAtEnd<'a>(&'a AtomicBool);

impl Drop for StopAtEnd<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn a_backup_of_a_library_in_use_is_of_one_moment() {
    let home = Home::new("in-use");
    let library = home.path("library.sqlite");
    drop(made_up_library(&home));
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let db = RusqliteBackend::open_existing(&library).unwrap();
            // A backup only reads, so nobody has to wait for it.
            db.execute_batch("PRAGMA busy_timeout = 0").unwrap();
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) {
                // A paper always comes with its tag, and the one before goes with it.
                db.execute_batch(&format!(
                    "BEGIN IMMEDIATE;
                     INSERT INTO items(key, item_type, title, data, date_added, date_modified) VALUES('BUSY{n:04}', 'book', 'busy', '{{}}', '2026', '2026');
                     INSERT INTO item_tags(item_key, tag) VALUES('BUSY{n:04}', 'busy');
                     DELETE FROM items WHERE key = 'BUSY{:04}';
                     COMMIT;",
                    n.max(1) - 1
                ))
                .unwrap();
                n += 1;
            }
        });
        let _stop = StopAtEnd(&stop);
        let started = Instant::now();
        let mut seen = Vec::new();
        for round in 0.. {
            let content = if round % 2 == 0 { Content::WithoutCacheData } else { Content::Everything };
            let out = home.path(&format!("backup{round}.sqlite"));
            write_backup(&library, Path::new(&out), content).unwrap();
            let copy = RusqliteBackend::open_library(&out).unwrap();
            let busy = rows(&copy, "SELECT key AS v FROM items WHERE key LIKE 'BUSY%'");
            assert!(busy.len() <= 1, "{busy:?}");
            assert_eq!(rows(&copy, "SELECT item_key AS v FROM item_tags WHERE tag = 'busy'"), busy);
            assert!(rows(&copy, "SELECT \"table\" AS v FROM pragma_foreign_key_check").is_empty());
            seen.extend(busy);
            if round >= 7 || started.elapsed() > Duration::from_secs(20) {
                break;
            }
        }
        seen.dedup();
        assert!(seen.len() > 1, "nobody wrote while the backups were made");
    });
}
