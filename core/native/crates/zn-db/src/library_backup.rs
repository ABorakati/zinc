//! Writes a backup of the library into one file, with or without the data that Zinc can make again.
//!
//! A backup is a library file with a mark in its `meta` table. When Zinc opens it as the library,
//! it makes the missing data again and removes the mark.

mod text_files;

pub use text_files::{TextFiles, library_from_text_files, write_backup_as_text_files};

use std::io::Read;
use std::path::{Path, PathBuf};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};

use crate::db::rusqlite_backend::RusqliteBackend;
use crate::files::storage::{RELATIVE_PREFIX, current_effective_base_dir, resolve_stored_path_with_base};
use crate::library_copies::{beside, finish_copy, pause_sync};
use crate::migrations::{
    SEARCH_INDEX_CHECKED, has_quick_all, has_tag_trigram, rebuild_quick_all, rebuild_quick_index, rebuild_tag_trigram,
};

/// The mark of a backup: [`COMPLETE`] or [`WITHOUT_CACHE_DATA`].
const BACKUP: &str = "library_backup";
const COMPLETE: &str = "complete";
const WITHOUT_CACHE_DATA: &str = "without_cache_data";
/// The library comes from a backup without cache data, and its files are not read again yet.
const FILES_TO_READ: &str = "files_to_read_after_restore";

/// The sources of text that Zinc can read from the file again: its own reader, and Zotero's. It
/// cannot for text that was recognised in scanned pages or that a plugin wrote.
const FROM_FILE: &str = "'document-worker', 'zotero-cache'";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    Everything,
    /// No search indexes, and no text of files that are still there.
    WithoutCacheData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    /// `false`: the file already held exactly this, and was not touched.
    pub changed: bool,
    pub bytes: u64,
}

/// Writes a backup of `library` to `out`. Only a backup is replaced, never another file, and only
/// once the new one is complete.
pub fn write_backup(library: &str, out: &Path, content: Content) -> CoreResult<Written> {
    if !Path::new(library).is_file() {
        return Err(CoreError::InvalidInput(format!("there is no library at {library}")));
    }
    check_target(out)?;
    let partial = beside(out, ".partial");
    // What a stopped backup left. SQLite would undo its journal in the new file.
    remove_partial(&partial)?;
    let written = write_and_compare(library, &partial, out, content);
    if !matches!(written, Ok(Written { changed: true, .. })) {
        let removed = remove_partial(&partial);
        if written.is_ok() {
            removed?;
        }
    }
    written
}

/// Only a backup is replaced, never another file.
fn check_target(out: &Path) -> CoreResult<()> {
    if std::fs::symlink_metadata(out).is_ok() && !is_backup(out) {
        return Err(CoreError::InvalidInput(format!(
            "{} is not a backup made by Zinc, so it was not replaced",
            out.display()
        )));
    }
    Ok(())
}

fn remove_partial(partial: &Path) -> CoreResult<()> {
    for file in [beside(partial, "-journal"), partial.to_owned()] {
        if let Err(e) = std::fs::remove_file(&file)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(CoreError::Io(format!("{} could not be removed: {e}", file.display())));
        }
    }
    Ok(())
}

fn write_and_compare(library: &str, partial: &Path, out: &Path, content: Content) -> CoreResult<Written> {
    let failed = |e: std::io::Error| CoreError::Io(format!("the backup could not be written: {e}"));
    match content {
        Content::Everything => {
            let target = SqlValue::Text(partial.to_string_lossy().into_owned());
            RusqliteBackend::open_existing(library)?.execute("VACUUM INTO ?", &[target])?;
            mark(&RusqliteBackend::open_file(&partial.to_string_lossy())?, COMPLETE)?;
        }
        Content::WithoutCacheData => copy_without_cache_data(library, partial)?,
    }
    let bytes = std::fs::metadata(partial).map_err(failed)?.len();
    let changed = !same_content(partial, out).map_err(failed)?;
    if changed {
        finish_copy(partial, out).map_err(failed)?;
    }
    Ok(Written { changed, bytes })
}

fn mark(db: &dyn SqlBackend, kind: &str) -> CoreResult<()> {
    db.execute(
        "INSERT OR REPLACE INTO meta(name, value) VALUES(?, ?)",
        &[SqlValue::Text(BACKUP.to_owned()), SqlValue::Text(kind.to_owned())],
    )
    .map(|_| ())
}

fn meta(db: &dyn SqlBackend, name: &str) -> CoreResult<Option<String>> {
    let rows = db.query_rows("SELECT value FROM meta WHERE name = ?", &[SqlValue::Text(name.to_owned())])?;
    Ok(rows.first().and_then(|row| row.get_str("value")).map(str::to_owned))
}

fn is_backup(file: &Path) -> bool {
    file.is_file()
        && RusqliteBackend::open_readonly(&file.to_string_lossy())
            .and_then(|db| meta(&db, BACKUP))
            .is_ok_and(|kind| kind.is_some())
}

fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    if !b.is_file() || std::fs::metadata(a)?.len() != std::fs::metadata(b)?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (std::fs::File::open(a)?, std::fs::File::open(b)?);
    let (mut left, mut right) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    loop {
        let read = a.read(&mut left)?;
        if read == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..read])?;
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

/// Copies row by row in the order of the rowids, which stay. So the file changes only where the
/// library did, and a backup program that splits files has little to store.
fn copy_without_cache_data(library: &str, partial: &Path) -> CoreResult<()> {
    let db = RusqliteBackend::open_file(&partial.to_string_lossy())?;
    // Nobody else has this file, and it is thrown away if anything fails.
    db.execute_batch("PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF; PRAGMA foreign_keys = OFF; PRAGMA busy_timeout = 10000;")?;
    db.execute("ATTACH DATABASE ? AS src", &[SqlValue::Text(library.to_owned())])?;
    // One transaction, so that all tables are of the same moment. `begin_transaction` would keep the
    // others from writing into the library until the backup is done.
    db.execute_batch("BEGIN")?;
    let tables = db.query_rows(
        "SELECT t.name, t.type, t.wr, m.sql FROM pragma_table_list t
         JOIN src.sqlite_master m ON m.type = 'table' AND m.name = t.name
         WHERE t.schema = 'src' AND t.type IN ('table', 'virtual') AND t.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
         ORDER BY m.rowid",
        &[],
    )?;
    let to_read = files_to_read(&db, library)?;
    db.execute_batch("CREATE TEMP TABLE to_read(key TEXT PRIMARY KEY)")?;
    for key in to_read {
        db.execute("INSERT INTO to_read VALUES(?)", &[SqlValue::Text(key)])?;
    }
    for table in &tables {
        let (Some(name), Some(sql)) = (table.get_str("name"), table.get_str("sql")) else { continue };
        db.execute_batch(sql)?;
        // The virtual tables are the search indexes, and this one belongs to one of them.
        if table.get_str("type") == Some("virtual") || name == "tag_trigram_ids" {
            continue;
        }
        let columns = db.query_rows("SELECT name FROM pragma_table_info(?, 'src')", &[SqlValue::Text(name.to_owned())])?;
        let mut columns: Vec<String> =
            columns.iter().filter_map(|c| c.get_str("name")).map(|c| format!("\"{c}\"")).collect();
        if table.get_i64("wr") == Some(0) {
            columns.insert(0, "rowid".to_owned());
        }
        let columns = columns.join(", ");
        let rows = match name {
            "fulltext" => "WHERE attachment_key NOT IN (SELECT key FROM to_read)".to_owned(),
            "meta" => format!("WHERE name <> '{SEARCH_INDEX_CHECKED}'"),
            _ => String::new(),
        };
        db.execute_batch(&format!("INSERT INTO main.\"{name}\"({columns}) SELECT {columns} FROM src.\"{name}\" {rows}"))?;
    }
    // The last number that each AUTOINCREMENT table gave out. SQLite makes this table with the first
    // of them, and it is the same version on both sides.
    if !db.query_rows("SELECT 1 FROM main.sqlite_master WHERE name = 'sqlite_sequence'", &[])?.is_empty() {
        db.execute_batch("DELETE FROM main.sqlite_sequence; INSERT INTO main.sqlite_sequence SELECT * FROM src.sqlite_sequence")?;
    }
    let others = db.query_rows(
        "SELECT sql FROM src.sqlite_master WHERE type <> 'table' AND sql IS NOT NULL ORDER BY type, rowid",
        &[],
    )?;
    for sql in others.iter().filter_map(|row| row.get_str("sql")) {
        db.execute_batch(sql)?;
    }
    mark(&db, WITHOUT_CACHE_DATA)?;
    db.commit()
}

/// The attachments whose text can be read from their file again.
fn files_to_read(db: &dyn SqlBackend, library: &str) -> CoreResult<Vec<String>> {
    // A limit of 0 turns the reading of files off.
    let off = "SELECT 1 FROM src.meta WHERE name IN ('fulltext_pdf_pages', 'fulltext_characters') AND value = '0'";
    if !db.query_rows(off, &[])?.is_empty() {
        return Ok(Vec::new());
    }
    let rows = db.query_rows(
        &format!(
            "SELECT f.attachment_key AS key, a.path FROM src.fulltext f
             JOIN src.attachments a ON a.item_key = f.attachment_key JOIN src.items i ON i.key = a.item_key
             WHERE f.source IN ({FROM_FILE}) AND a.path IS NOT NULL AND i.deleted = 0"
        ),
        &[],
    )?;
    let relative = rows.iter().any(|row| row.get_str("path").is_some_and(|p| p.starts_with(RELATIVE_PREFIX)));
    let base = if relative { current_effective_base_dir(Some(library), None) } else { None };
    Ok(rows
        .iter()
        .filter(|row| {
            resolve_stored_path_with_base(row.get_str("path"), base.as_deref())
                .is_some_and(|path| PathBuf::from(path).is_file())
        })
        .filter_map(|row| row.get_str("key"))
        .map(str::to_owned)
        .collect())
}

/// Called when `db` is opened as a library: if it is a backup, it becomes an ordinary library that
/// does not sync by itself.
pub(crate) fn finish_restored_backup(db: &dyn SqlBackend) -> CoreResult<()> {
    let Some(kind) = meta(db, BACKUP)? else { return Ok(()) };
    db.execute_batch("PRAGMA journal_mode = WAL")?;
    db.begin_transaction()?;
    let finished = (|| {
        pause_sync(db)?;
        if kind == WITHOUT_CACHE_DATA {
            rebuild_quick_index(db)?;
            if has_quick_all(db)? {
                rebuild_quick_all(db)?;
            }
            if has_tag_trigram(db)? {
                rebuild_tag_trigram(db)?;
            }
            db.execute("INSERT OR REPLACE INTO meta(name, value) VALUES(?, '1')", &[SqlValue::Text(FILES_TO_READ.to_owned())])?;
        }
        db.execute("DELETE FROM meta WHERE name = ?", &[SqlValue::Text(BACKUP.to_owned())])?;
        db.commit()
    })();
    if finished.is_err() {
        let _ = db.rollback();
    }
    finished
}

/// Whether the files have to be read again, because the library was restored from a backup without
/// their text.
pub fn has_files_to_read(db: &dyn SqlBackend) -> CoreResult<bool> {
    Ok(meta(db, FILES_TO_READ)?.is_some())
}

pub fn files_are_read(db: &dyn SqlBackend) -> CoreResult<()> {
    db.execute("DELETE FROM meta WHERE name = ?", &[SqlValue::Text(FILES_TO_READ.to_owned())]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zn-library-backup-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self, name: &str) -> String {
            self.0.join(name).to_string_lossy().into_owned()
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> =
                std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Papers with a PDF each: one that is there, one that is gone, one with recognised text. The
    /// first paper was deleted, so the rowids have a gap.
    fn library(folder: &Folder) -> RusqliteBackend {
        let db = RusqliteBackend::open_library(&folder.path("library.sqlite")).unwrap();
        db.execute_batch("INSERT INTO items(key, item_type, title, data, date_added, date_modified) VALUES('GONE0000', 'book', 'x', '{}', '2026', '2026')").unwrap();
        for (paper, file, source, there) in [
            ("PAPER001", "PDF00001", "document-worker", true),
            ("PAPER002", "PDF00002", "document-worker", false),
            ("PAPER003", "PDF00003", "ocr", true),
            ("PAPER004", "PDF00004", "zotero-cache", true),
        ] {
            let path = folder.path(&format!("{file}.pdf"));
            if there {
                std::fs::write(&path, "pdf").unwrap();
            }
            db.execute_batch(&format!(
                "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
                   VALUES('{paper}', 'book', 'Cold atoms', '{{\"title\":\"Cold atoms\"}}', '2026', '2026');
                 INSERT INTO items(key, item_type, parent_key, data, date_added, date_modified)
                   VALUES('{file}', 'attachment', '{paper}', '{{}}', '2026', '2026');
                 INSERT INTO attachments(item_key, link_mode, path) VALUES('{file}', 'linked_file', '{path}');
                 INSERT INTO item_tags(item_key, tag) VALUES('{paper}', 'lattice');
                 INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('{file}', 'text of {file}', '{source}', '2026');"
            ))
            .unwrap();
        }
        db.execute_batch(
            "DELETE FROM items WHERE key = 'GONE0000';
             INSERT INTO meta(name, value) VALUES('search_index_checked', 'done');
             INSERT INTO search(rowid, title) SELECT rowid, title FROM items WHERE parent_key IS NULL;",
        )
        .unwrap();
        db
    }

    fn rows(db: &dyn SqlBackend, sql: &str) -> Vec<String> {
        db.query_rows(sql, &[]).unwrap().iter().map(|r| format!("{:?}", r.at(0))).collect()
    }

    /// Every row of every table that holds data of the user. `sync_state` differs: a restored library
    /// does not sync by itself.
    fn data(db: &dyn SqlBackend) -> Vec<(String, Vec<String>)> {
        let tables = db
            .query_rows(
                "SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'table'
                   AND name NOT LIKE 'sqlite_%' AND name NOT IN ('meta', 'fulltext', 'sync_state') ORDER BY name",
                &[],
            )
            .unwrap();
        tables
            .iter()
            .map(|t| {
                let name = t.get_str("name").unwrap().to_owned();
                let columns = db.query_rows(&format!("PRAGMA table_info(\"{name}\")"), &[]).unwrap();
                let all: Vec<_> = columns.iter().map(|c| format!("quote(\"{}\")", c.get_str("name").unwrap())).collect();
                let found = rows(db, &format!("SELECT {} FROM \"{name}\"", all.join(" || '|' || ")));
                (name, found)
            })
            .collect()
    }

    #[test]
    fn a_backup_without_cache_data_becomes_the_same_library_again() {
        let folder = Folder::new("round-trip");
        let db = library(&folder);
        let (from, out) = (folder.path("library.sqlite"), folder.path("backup.sqlite"));
        let before = data(&db);
        let rowids = rows(&db, "SELECT rowid || key FROM items ORDER BY rowid");
        // More than the highest number in the table: SQLite must not give out those of deleted rows again.
        db.execute_batch("UPDATE sqlite_sequence SET seq = seq + 7").unwrap();
        let numbers = "SELECT name || seq FROM sqlite_sequence ORDER BY name";
        assert!(!rows(&db, numbers).is_empty());

        let written = write_backup(&from, Path::new(&out), Content::WithoutCacheData).unwrap();
        assert!(written.changed && written.bytes == std::fs::metadata(&out).unwrap().len());
        {
            let copy = RusqliteBackend::open_readonly(&out).unwrap();
            assert_eq!(
                rows(&copy, "SELECT attachment_key FROM fulltext ORDER BY 1"),
                rows(&db, "SELECT attachment_key FROM fulltext WHERE attachment_key IN ('PDF00002', 'PDF00003') ORDER BY 1"),
            );
            for index in ["search", "quick_search", "quick_all", "tag_trigram", "tag_trigram_ids"] {
                assert!(rows(&copy, &format!("SELECT rowid FROM {index}")).is_empty(), "{index}");
            }
            let objects = "SELECT type || name || sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_stat%' AND sql IS NOT NULL ORDER BY 1";
            assert_eq!(rows(&copy, objects), rows(&db, objects));
            assert!(meta(&copy, SEARCH_INDEX_CHECKED).unwrap().is_none());
            assert_eq!(rows(&copy, numbers), rows(&db, numbers));
        }

        let restored = RusqliteBackend::open_library(&out).unwrap();
        assert_eq!(data(&restored), before);
        assert_eq!(rows(&restored, "SELECT rowid || key FROM items ORDER BY rowid"), rowids);
        for (index, words) in [("quick_search", "atoms"), ("quick_all", "atoms"), ("tag_trigram", "lattice")] {
            let found = format!("SELECT rowid FROM {index} WHERE {index} MATCH '{words}' ORDER BY 1");
            assert_eq!(rows(&restored, &found), rows(&db, &found), "{index}");
            assert!(!rows(&restored, &found).is_empty(), "{index}");
        }
        assert_eq!(rows(&restored, "PRAGMA journal_mode"), rows(&db, "PRAGMA journal_mode"));
        assert!(has_files_to_read(&restored).unwrap());
        files_are_read(&restored).unwrap();
        assert!(!has_files_to_read(&restored).unwrap());
    }

    #[test]
    fn an_unchanged_library_leaves_the_backup_alone() {
        let folder = Folder::new("unchanged");
        let db = library(&folder);
        let from = folder.path("library.sqlite");
        let names = folder.names();
        for content in [Content::Everything, Content::WithoutCacheData] {
            let out = folder.0.join("backup.sqlite");
            let write = || write_backup(&from, &out, content).unwrap().changed;
            assert!(write());
            let made = std::fs::metadata(&out).unwrap().modified().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(!write(), "{content:?}");
            assert!(!beside(&out, ".partial").exists());
            assert_eq!(std::fs::metadata(&out).unwrap().modified().unwrap(), made);
            db.execute_batch("UPDATE items SET title = title || '!' WHERE key = 'PAPER001'").unwrap();
            assert!(write(), "{content:?}");
            std::fs::remove_file(&out).unwrap();
        }
        assert_eq!(folder.names(), names, "nothing is left beside the backup");
    }

    #[test]
    fn a_complete_backup_has_everything() {
        let folder = Folder::new("complete");
        let db = library(&folder);
        let out = folder.path("backup.sqlite");
        write_backup(&folder.path("library.sqlite"), Path::new(&out), Content::Everything).unwrap();
        let restored = RusqliteBackend::open_library(&out).unwrap();
        assert_eq!(data(&restored), data(&db));
        assert_eq!(rows(&restored, "SELECT content FROM fulltext"), rows(&db, "SELECT content FROM fulltext"));
        assert_eq!(rows(&restored, "SELECT rowid FROM search"), rows(&db, "SELECT rowid FROM search"));
        assert!(!has_files_to_read(&restored).unwrap());
    }

    #[test]
    fn text_stays_in_the_backup_when_reading_files_is_turned_off() {
        let folder = Folder::new("reading-off");
        let db = library(&folder);
        let out = folder.0.join("backup.sqlite");
        let texts = || {
            write_backup(&folder.path("library.sqlite"), &out, Content::WithoutCacheData).unwrap();
            rows(&RusqliteBackend::open_readonly(&out.to_string_lossy()).unwrap(), "SELECT attachment_key FROM fulltext").len()
        };
        assert_eq!(texts(), 2);
        db.execute_batch("INSERT INTO meta(name, value) VALUES('fulltext_characters', '0')").unwrap();
        assert_eq!(texts(), 4);
    }

    #[test]
    fn files_of_a_stopped_backup_are_removed_first() {
        for content in [Content::WithoutCacheData, Content::Everything] {
            let folder = Folder::new("stopped");
            drop(library(&folder));
            for name in ["backup.sqlite.partial", "backup.sqlite.partial-journal"] {
                std::fs::write(folder.0.join(name), "left").unwrap();
            }
            write_backup(&folder.path("library.sqlite"), &folder.0.join("backup.sqlite"), content).unwrap();
            assert!(!folder.names().iter().any(|n| n.contains("partial")), "{:?}", folder.names());
        }
    }

    #[test]
    fn only_a_backup_is_replaced() {
        let folder = Folder::new("other-files");
        drop(library(&folder));
        let from = folder.path("library.sqlite");
        drop(RusqliteBackend::open_library(&folder.path("other.sqlite")).unwrap());
        std::fs::write(folder.0.join("text.sqlite"), "text").unwrap();
        for name in ["library.sqlite", "other.sqlite", "text.sqlite"] {
            let before = std::fs::read(folder.0.join(name)).unwrap();
            let error = write_backup(&from, &folder.0.join(name), Content::WithoutCacheData).unwrap_err().to_string();
            assert!(error.contains("not a backup made by Zinc"), "{error}");
            assert!(std::fs::read(folder.0.join(name)).unwrap() == before, "{name}");
        }
        let names = folder.names();
        for content in [Content::WithoutCacheData, Content::Everything] {
            assert!(write_backup(&folder.path("missing.sqlite"), &folder.0.join("backup.sqlite"), content).is_err());
            assert_eq!(folder.names(), names);
        }
    }
}
