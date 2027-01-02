//! A backup as a folder of small text files, for backup programs that store only what changed.
//!
//! Each file holds a small part of the records as SQL, so a change touches a few small files and
//! leaves all others as they are. `files.txt` has the checksum of every file. The `sqlite3` program can put the
//! library together without Zinc.

use std::collections::BTreeMap;
use std::path::Path;

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_base::util::sha256::sha256_hex;

use super::{check_target, copy_without_cache_data, remove_partial};
use crate::db::rusqlite_backend::RusqliteBackend;
use crate::library_copies::{beside, finish_copy};

const README: &str = "README.txt";
const LIST: &str = "files.txt";
const TABLES: &str = "1-tables.sql";
const RECORDS: &str = "2-records";
const INDEXES: &str = "3-indexes-and-triggers.sql";
const LAST_NUMBERS: &str = "4-last-numbers.sql";

/// The first line of the README says that a folder is such a backup.
const MARK: &str = "Backup of a Zinc library as text files, format 1\n";
const README_TEXT: &str = "
This folder holds a whole library as SQL. PDFs and other attached files are not in it, and neither are
the search index and the text extracted from PDFs: Zinc makes these again. Do not change or remove single
files, because they belong together.

To get one library file back:

    zinc join-backup-files --backup-folder <this folder> --output-path <new file>.sqlite

Without Zinc, in this folder, with the sqlite3 program on macOS or Linux:

    grep '[.]sql$' files.txt | cut -c67- | xargs cat | sqlite3 -bail -safe ../new.sqlite

files.txt has the SHA-256 checksum of every file. To check them:

    shasum -a 256 -c files.txt
";

/// A file holds the records whose rowids are the same without their last 7 bits: 128 of them.
const BITS: u32 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextFiles {
    pub files: usize,
    /// The files that were written, or removed because their records are gone.
    pub changed: usize,
    pub bytes: u64,
}

/// Writes `library` without cache data into `folder`, and touches only the files that changed. The
/// folder must be empty or such a backup. Nothing in it changes before the new files have been put
/// together to a library again and everything in it was the same.
pub fn write_backup_as_text_files(library: &str, folder: &Path) -> CoreResult<TextFiles> {
    if !Path::new(library).is_file() {
        return Err(CoreError::InvalidInput(format!("there is no library at {library}")));
    }
    if !is_empty(folder)? && !is_text_backup(folder) {
        return Err(CoreError::InvalidInput(format!(
            "{} is not empty and not a backup made by Zinc, so nothing was written",
            folder.display()
        )));
    }
    let new = beside(folder, ".zinc-partial");
    remove_folder(&new)?;
    let written = write(library, folder, &new);
    let removed = remove_folder(&new);
    let written = written?;
    removed.map(|()| written)
}

fn write(library: &str, folder: &Path, new: &Path) -> CoreResult<TextFiles> {
    std::fs::create_dir_all(new).map_err(|e| failed(new, &e))?;
    let copy = new.join("library.sqlite");
    copy_without_cache_data(library, &copy)?;
    let db = RusqliteBackend::open_readonly(&copy.to_string_lossy())?;

    let (mut list, mut changed, mut bytes) = (BTreeMap::new(), Vec::new(), 0);
    let mut add = |name: &str, text: &[u8], list: &mut BTreeMap<String, String>| {
        bytes += text.len() as u64;
        if !std::fs::read(folder.join(name)).is_ok_and(|old| old == text) {
            let file = new.join(name);
            std::fs::create_dir_all(file.parent().unwrap_or(new)).map_err(|e| failed(&file, &e))?;
            std::fs::write(&file, text).map_err(|e| failed(&file, &e))?;
            changed.push(name.to_owned());
        }
        list.insert(name.to_owned(), sha256_hex(text));
        Ok(())
    };
    add(README, format!("{MARK}{README_TEXT}").as_bytes(), &mut list)?;
    each_file(&db, &mut |name, text| add(name, text, &mut list))?;
    drop(db);
    let sums: String = list.iter().map(|(name, sum)| format!("{sum}  {name}\n")).collect();
    add(LIST, sums.as_bytes(), &mut list)?;
    // Only files of the last backup are removed, never one that somebody added.
    let gone: Vec<String> = read_list(folder)
        .unwrap_or_default()
        .into_keys()
        .filter(|name| is_record_file(name) && !list.contains_key(name) && folder.join(name).exists())
        .collect();

    let result = TextFiles { files: list.len(), changed: changed.len() + gone.len(), bytes };
    if result.changed == 0 {
        return Ok(result);
    }
    list.remove(LIST);
    let read = |name: &str| std::fs::read(new.join(name)).or_else(|_| std::fs::read(folder.join(name)));
    let check = new.join("check.sqlite");
    put_together(&read, &list, &check)?;
    check_same(&copy, &check)?;

    let put = |name: &str| {
        let file = folder.join(name);
        std::fs::create_dir_all(file.parent().unwrap_or(folder)).map_err(|e| failed(&file, &e))?;
        std::fs::rename(new.join(name), &file).map_err(|e| failed(&file, &e))
    };
    // The list comes last: it does not fit if this stops in between, and the next backup repairs that.
    for name in changed.iter().filter(|name| *name != LIST) {
        put(name)?;
    }
    for name in &gone {
        std::fs::remove_file(folder.join(name)).map_err(|e| failed(&folder.join(name), &e))?;
    }
    if changed.iter().any(|name| name == LIST) {
        put(LIST)?;
    }
    Ok(result)
}

/// Puts the library in `folder` together in the file `out`, a backup like the one that
/// [`write_backup`](super::write_backup) makes without cache data. Returns its size.
pub fn library_from_text_files(folder: &Path, out: &Path) -> CoreResult<u64> {
    if !is_text_backup(folder) {
        return Err(CoreError::InvalidInput(format!("{} is not a backup as text files made by Zinc", folder.display())));
    }
    check_target(out)?;
    let list = read_list(folder)?;
    let partial = beside(out, ".partial");
    remove_partial(&partial)?;
    let finished = put_together(&|name| std::fs::read(folder.join(name)), &list, &partial)
        .and_then(|()| finish_copy(&partial, out).map_err(|e| failed(out, &e)));
    if finished.is_err() {
        let _ = remove_partial(&partial);
    }
    finished?;
    std::fs::metadata(out).map(|file| file.len()).map_err(|e| failed(out, &e))
}

fn failed(path: &Path, e: &std::io::Error) -> CoreError {
    CoreError::Io(format!("{}: {e}", path.display()))
}

fn is_empty(folder: &Path) -> CoreResult<bool> {
    match std::fs::read_dir(folder) {
        // Finder writes its own file into each folder that it shows.
        Ok(entries) => Ok(entries.flatten().all(|entry| entry.file_name() == ".DS_Store")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(failed(folder, &e)),
    }
}

fn is_text_backup(folder: &Path) -> bool {
    std::fs::read(folder.join(README)).is_ok_and(|text| text.starts_with(MARK.as_bytes()))
}

fn remove_folder(folder: &Path) -> CoreResult<()> {
    match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(failed(folder, &e)),
        _ => Ok(()),
    }
}

fn is_plain(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `name` is a file with records: `2-records/<table>/<number>.sql`.
fn is_record_file(name: &str) -> bool {
    let mut parts = name.split('/');
    parts.next() == Some(RECORDS)
        && parts.next().is_some_and(is_plain)
        && parts.next().and_then(|file| file.strip_suffix(".sql")).is_some_and(|n| is_plain(n.trim_start_matches('-')))
        && parts.next().is_none()
}

fn read_list(folder: &Path) -> CoreResult<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(folder.join(LIST)).map_err(|e| failed(&folder.join(LIST), &e))?;
    text.lines()
        .map(|line| {
            let (sum, name) = line.split_once("  ").unwrap_or_default();
            if is_record_file(name) || [README, TABLES, INDEXES, LAST_NUMBERS].contains(&name) {
                Ok((name.to_owned(), sum.to_owned()))
            } else {
                Err(CoreError::InvalidInput(format!("{LIST} is damaged at: {line}")))
            }
        })
        .collect()
}

/// Calls `add` with the name and the text of each file of the library `db`.
fn each_file(db: &dyn SqlBackend, add: &mut dyn FnMut(&str, &[u8]) -> CoreResult<()>) -> CoreResult<()> {
    let tables = db.query_rows(
        "SELECT t.name, t.type, t.wr, m.sql FROM pragma_table_list t
         JOIN sqlite_master m ON m.type = 'table' AND m.name = t.name
         WHERE t.schema = 'main' AND t.type IN ('table', 'virtual') AND t.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
         ORDER BY m.rowid",
        &[],
    )?;
    let sql_of = |rows: &[zn_base::traits::SqlRow]| -> String {
        rows.iter().filter_map(|row| row.get_str("sql")).map(|sql| format!("{sql};\n")).collect()
    };
    add(TABLES, sql_of(&tables).as_bytes())?;
    // The search tables are virtual ones and empty: Zinc fills them again.
    for table in tables.iter().filter(|table| table.get_str("type") == Some("table")) {
        let name = table.get_str("name").filter(|name| is_plain(name)).ok_or_else(|| {
            CoreError::InvalidInput(format!("a table has an unusual name: {:?}", table.get_str("name")))
        })?;
        let columns = db.query_rows("SELECT name FROM pragma_table_info(?)", &[SqlValue::Text(name.to_owned())])?;
        let mut columns: Vec<String> =
            columns.iter().filter_map(|c| c.get_str("name")).map(|c| format!("\"{}\"", c.replace('"', "\"\""))).collect();
        let with_rowid = table.get_i64("wr") == Some(0);
        if with_rowid {
            columns.insert(0, "rowid".to_owned());
        }
        let insert = format!("INSERT INTO \"{name}\"({}) VALUES\n", columns.join(", "));
        let text = |records: &[Vec<u8>]| [insert.as_bytes(), &records.join(&b",\n"[..]), b";\n"].concat();
        if with_rowid {
            for part in db.query_rows(&format!("SELECT DISTINCT rowid >> {BITS} AS part FROM \"{name}\" ORDER BY 1"), &[])? {
                let part = part.get_i64("part").unwrap_or_default();
                let first = part << BITS;
                let found = records(db, name, &columns, &format!("WHERE rowid BETWEEN {first} AND {}", first + ((1 << BITS) - 1)))?;
                add(&format!("{RECORDS}/{name}/{part:08}.sql"), &text(&found))?;
            }
        } else {
            // No numbers to split by: the checksum of a record says which of 256 files it is in.
            let mut parts: BTreeMap<String, Vec<Vec<u8>>> = BTreeMap::new();
            for record in records(db, name, &columns, "")? {
                parts.entry(sha256_hex(&record)[..2].to_owned()).or_default().push(record);
            }
            for (part, mut found) in parts {
                found.sort();
                add(&format!("{RECORDS}/{name}/{part}.sql"), &text(&found))?;
            }
        }
    }
    let others = db.query_rows(
        "SELECT sql FROM sqlite_master WHERE type <> 'table' AND sql IS NOT NULL ORDER BY type, name",
        &[],
    )?;
    add(INDEXES, sql_of(&others).as_bytes())?;
    // The last number that each AUTOINCREMENT table gave out. Inserting records has changed it.
    let mut numbers = String::new();
    if !db.query_rows("SELECT 1 FROM sqlite_master WHERE name = 'sqlite_sequence'", &[])?.is_empty() {
        let rows = db.query_rows(
            "SELECT 'INSERT INTO sqlite_sequence(name, seq) VALUES(' || quote(name) || ', ' || quote(seq) || ')' AS sql
             FROM sqlite_sequence ORDER BY name",
            &[],
        )?;
        numbers = format!("DELETE FROM sqlite_sequence;\n{}", sql_of(&rows));
    }
    add(LAST_NUMBERS, numbers.as_bytes())
}

/// The records of a table as SQL values, `(1, 'text', NULL)`, in the order of the table.
fn records(db: &dyn SqlBackend, table: &str, columns: &[String], rows: &str) -> CoreResult<Vec<Vec<u8>>> {
    let order = if columns[0] == "rowid" { "ORDER BY rowid" } else { "" };
    let read = |value: &dyn Fn(&String) -> String| -> CoreResult<Vec<Vec<u8>>> {
        let values: Vec<String> = columns.iter().map(value).collect();
        // As bytes: reading text would replace what is not valid UTF-8.
        let sql = format!("SELECT CAST('(' || {} || ')' AS BLOB) AS record FROM \"{table}\" {rows} {order}", values.join(" || ', ' || "));
        Ok(db.query_rows(&sql, &[])?.iter().filter_map(|row| row.get_blob("record")).map(<[u8]>::to_vec).collect())
    };
    let as_hex = |c: &String| format!("'CAST(X''' || hex({c}) || ''' AS TEXT)'");
    let found = read(&|c| {
        // `quote` ends a text at a zero character.
        format!("CASE WHEN typeof({c}) = 'text' AND instr({c}, char(0)) > 0 THEN {} ELSE quote({c}) END", as_hex(c))
    })?;
    if found.iter().all(|record| std::str::from_utf8(record).is_ok()) {
        return Ok(found);
    }
    read(&|c| format!("CASE WHEN typeof({c}) = 'text' THEN {} ELSE quote({c}) END", as_hex(c)))
}

/// Makes the library file `out` from the files of `list`, after comparing their checksums.
fn put_together(
    read: &dyn Fn(&str) -> std::io::Result<Vec<u8>>,
    list: &BTreeMap<String, String>,
    out: &Path,
) -> CoreResult<()> {
    let needed = [TABLES, INDEXES, LAST_NUMBERS].into_iter().filter(|name| !list.contains_key(*name));
    let mut bad: Vec<String> = needed.map(|name| format!("{name} (not in {LIST})")).collect();
    // In the order of their names, which is the one they are needed in.
    let mut texts = Vec::new();
    for (name, sum) in list {
        match read(name) {
            Ok(text) if *sum == sha256_hex(&text) => texts.push((name, text)),
            Ok(_) => bad.push(format!("{name} (changed)")),
            Err(e) => bad.push(format!("{name} ({e})")),
        }
    }
    if !bad.is_empty() {
        let more = if bad.len() > 5 { format!(" and {} more", bad.len() - 5) } else { String::new() };
        return Err(CoreError::InvalidInput(format!(
            "these files of the backup are missing or damaged: {}{more}",
            bad.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
        )));
    }
    let db = RusqliteBackend::open_file(&out.to_string_lossy())?;
    // Nobody else has this file, and it is thrown away if anything fails.
    db.execute_batch("PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF; PRAGMA foreign_keys = OFF; BEGIN;")?;
    // The files can write into this library only, whoever made them.
    db.forbid_other_files()?;
    for (name, text) in texts.into_iter().filter(|(name, _)| *name != README) {
        let sql = std::str::from_utf8(&text).map_err(|e| CoreError::InvalidInput(format!("{name}: {e}")))?;
        db.execute_batch(sql).map_err(|e| CoreError::Sql(format!("{name}: {e}")))?;
    }
    db.commit()
}

/// Compares two library files in every table, index, trigger and value, without using the text files.
fn check_same(library: &Path, again: &Path) -> CoreResult<()> {
    let db = RusqliteBackend::open_readonly(&library.to_string_lossy())?;
    db.execute("ATTACH ? AS again", &[SqlValue::Text(again.to_string_lossy().into_owned())])?;
    let same = |what: &str, columns: &str, from: &str, rows: &str| -> CoreResult<()> {
        let sql = format!(
            "SELECT (SELECT count(*) FROM main.{from} {rows}) = (SELECT count(*) FROM again.{from} {rows})
               AND NOT EXISTS (SELECT {columns} FROM main.{from} {rows} EXCEPT SELECT {columns} FROM again.{from} {rows}) AS same"
        );
        if db.query_rows(&sql, &[])?.first().and_then(|row| row.get_i64("same")) == Some(1) {
            return Ok(());
        }
        Err(CoreError::Io(format!("the backup was not written, because {what} was not the same as in the library")))
    };
    same("the list of tables", "type, name, tbl_name, sql", "sqlite_master", "WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\'")?;
    let tables = db.query_rows(
        "SELECT name, wr FROM pragma_table_list WHERE schema = 'main' AND type = 'table' AND name <> 'sqlite_schema'
           AND name NOT LIKE 'sqlite\\_stat%' ESCAPE '\\'",
        &[],
    )?;
    for table in tables {
        let name = table.get_str("name").unwrap_or_default();
        let columns = db.query_rows("SELECT name FROM pragma_table_info(?)", &[SqlValue::Text(name.to_owned())])?;
        // Equal numbers can differ in their type, and equal texts in upper and lower case.
        let mut values: Vec<String> = columns
            .iter()
            .filter_map(|c| c.get_str("name"))
            .map(|c| format!("\"{c}\", typeof(\"{c}\"), CAST(\"{c}\" AS BLOB)"))
            .collect();
        if table.get_i64("wr") == Some(0) && name != "sqlite_sequence" {
            values.push("rowid".to_owned());
        }
        same(&format!("the table {name}"), &values.join(", "), &format!("\"{name}\""), "")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zn-text-files-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn at(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn library(&self) -> String {
            self.at("library.sqlite").to_string_lossy().into_owned()
        }

        fn back_up(&self) -> CoreResult<TextFiles> {
            write_backup_as_text_files(&self.library(), &self.at("backup"))
        }

        /// Every file of the backup with its text.
        fn files(&self) -> BTreeMap<String, Vec<u8>> {
            let backup = self.at("backup");
            let mut names = read_list(&backup).unwrap();
            names.insert(LIST.to_owned(), String::new());
            names.into_keys().map(|name| (name.clone(), std::fs::read(backup.join(&name)).unwrap())).collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 300 papers with a tag each, so their records need three files.
    fn library(folder: &Folder) -> RusqliteBackend {
        let db = RusqliteBackend::open_library(&folder.library()).unwrap();
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300)
             INSERT INTO items(key, item_type, title, data, date_added, date_modified)
               SELECT printf('PAPER%03d', i), 'book', 'Title ' || i, '{}', '2026', '2026' FROM n;
             INSERT INTO item_tags(item_key, tag) SELECT key, 'lattice' FROM items;
             DELETE FROM sync_outbox; DELETE FROM change_log",
        )
        .unwrap();
        db
    }

    fn records_of(db: &RusqliteBackend, table: &str) -> Vec<Vec<u8>> {
        let columns = db.query_rows("SELECT name FROM pragma_table_info(?)", &[SqlValue::Text(table.to_owned())]).unwrap();
        let columns: Vec<String> = columns.iter().map(|c| format!("\"{}\"", c.get_str("name").unwrap())).collect();
        records(db, table, &columns, "").unwrap()
    }

    #[test]
    fn a_change_writes_few_files_and_an_unchanged_library_none() {
        let folder = Folder::new("few");
        let db = library(&folder);
        let first = folder.back_up().unwrap();
        assert_eq!((first.files, first.files), (first.changed, folder.files().len()));
        assert_eq!(first.bytes, folder.files().values().map(|text| text.len() as u64).sum::<u64>());
        assert!(!folder.at("backup.zinc-partial").exists());
        let again = folder.back_up().unwrap();
        assert_eq!(again, TextFiles { changed: 0, ..first });

        let before = folder.files();
        db.execute_batch("UPDATE items SET title = 'New' WHERE key = 'PAPER150'; DELETE FROM sync_outbox; DELETE FROM change_log").unwrap();
        let changed = folder.back_up().unwrap();
        let after = folder.files();
        let other: Vec<&str> = after.keys().filter(|name| before.get(*name) != after.get(*name)).map(String::as_str).collect();
        assert!(other.contains(&"2-records/items/00000001.sql") && other.contains(&LIST), "{other:?}");
        assert!(!other.contains(&"2-records/items/00000000.sql"), "{other:?}");
        assert_eq!(changed.changed, other.len());
        assert!(other.len() <= 6, "{other:?}");

        db.execute_batch("DELETE FROM items WHERE key > 'PAPER255'").unwrap();
        let removed = folder.back_up().unwrap();
        assert!(!folder.at("backup/2-records/items/00000002.sql").exists(), "its records are gone");
        let last = folder.files();
        let names: std::collections::BTreeSet<&String> = after.keys().chain(last.keys()).collect();
        assert_eq!(removed.changed, names.into_iter().filter(|name| after.get(*name) != last.get(*name)).count());
    }

    #[test]
    fn every_value_comes_back() {
        let folder = Folder::new("values");
        let db = library(&folder);
        db.execute_batch(crate::db::item_ident::ITEM_IDENT_SCHEMA_SQL).unwrap();
        db.execute_batch(
            "INSERT INTO meta(name, value) VALUES
               ('quotes', 'it''s; \"two\"' || char(10) || '-- lines' || char(13)), ('zero', 'a' || char(0) || 'b'),
               ('bytes', CAST(X'61FF62' AS TEXT)), ('blob', X'00FF'), ('number', 0.1 + 0.2), ('large', 9007199254740993),
               ('empty', ''), ('infinite', 9e999), ('greek', 'λ 原子');
             INSERT INTO item_ident(library_id, kind, value, item_key) VALUES(1, 'doi', '10.1/it''s', 'PAPER001');
             UPDATE items SET rowid = -5 WHERE key = 'PAPER002';
             UPDATE items SET rowid = 99999999999 WHERE key = 'PAPER003'",
        )
        .unwrap();
        folder.back_up().unwrap();
        let out = folder.at("again.sqlite");
        assert_eq!(library_from_text_files(&folder.at("backup"), &out).unwrap(), std::fs::metadata(&out).unwrap().len());
        assert!(super::super::is_backup(&out), "Zinc rebuilds the search index when it opens the file");

        let back = RusqliteBackend::open_readonly(&out.to_string_lossy()).unwrap();
        let values = "SELECT name || ' ' || typeof(value) || ' ' || hex(value) || ' ' || coalesce(value = 0.1 + 0.2, '') AS v
                      FROM meta WHERE name NOT IN ('library_backup', 'search_index_checked') ORDER BY name";
        let list = |db: &RusqliteBackend| -> Vec<String> {
            db.query_rows(values, &[]).unwrap().iter().map(|r| r.get_str("v").unwrap().to_owned()).collect()
        };
        assert_eq!(list(&back), list(&db));
        for table in ["items", "item_tags", "item_ident", "libraries"] {
            assert_eq!(records_of(&back, table), records_of(&db, table), "{table}");
        }
        let rowids = "SELECT group_concat(rowid) AS v FROM (SELECT rowid FROM items ORDER BY key)";
        assert_eq!(back.query_rows(rowids, &[]).unwrap()[0].get_str("v"), db.query_rows(rowids, &[]).unwrap()[0].get_str("v"));
    }

    #[test]
    fn only_a_backup_or_an_empty_folder_is_written_to() {
        let folder = Folder::new("foreign");
        let db = library(&folder);
        std::fs::create_dir(folder.at("backup")).unwrap();
        std::fs::write(folder.at("backup/thesis.txt"), "mine").unwrap();
        assert!(folder.back_up().is_err());
        assert_eq!(std::fs::read_dir(folder.at("backup")).unwrap().count(), 1);
        std::fs::remove_file(folder.at("backup/thesis.txt")).unwrap();
        folder.back_up().unwrap();

        // Files that others put into the backup stay.
        let added = ["thesis.txt", "2-records/notes.txt", "2-records/items/notes.sql", "2-records/items/00000077.sql"];
        for name in added {
            std::fs::write(folder.at("backup").join(name), "mine").unwrap();
        }
        assert_eq!(folder.back_up().unwrap().changed, 0);
        db.execute_batch("DELETE FROM items WHERE key > 'PAPER255'").unwrap();
        folder.back_up().unwrap();
        for name in added {
            assert_eq!(std::fs::read(folder.at("backup").join(name)).unwrap(), b"mine", "{name}");
        }
        library_from_text_files(&folder.at("backup"), &folder.at("again.sqlite")).unwrap();
        assert!(write_backup_as_text_files(&folder.at("none.sqlite").to_string_lossy(), &folder.at("new")).is_err());
        assert!(!folder.at("new").exists());
    }

    #[test]
    fn a_changed_list_cannot_remove_another_file() {
        let folder = Folder::new("list");
        let _db = library(&folder);
        folder.back_up().unwrap();
        let list = std::fs::read_to_string(folder.at("backup/files.txt")).unwrap();
        for name in ["../mine.sql", "mine.sql", "2-records/mine.sql", "2-records/../mine.sql", "2-records/items/mine.txt"] {
            let mine = folder.at("backup").join(name);
            std::fs::write(&mine, "mine").unwrap();
            std::fs::write(folder.at("backup/files.txt"), format!("{list}{}  {name}\n", sha256_hex(b"mine"))).unwrap();
            assert!(library_from_text_files(&folder.at("backup"), &folder.at("again.sqlite")).is_err(), "{name}");
            folder.back_up().unwrap();
            assert_eq!(std::fs::read(&mine).unwrap(), b"mine", "{name}");
            assert_eq!(std::fs::read_to_string(folder.at("backup/files.txt")).unwrap(), list, "{name}");
        }
    }

    #[test]
    fn only_files_with_records_have_the_name_of_one() {
        for name in ["2-records/items/00000000.sql", "2-records/item_tags/-0000001.sql"] {
            assert!(is_record_file(name), "{name}");
        }
        for name in [
            "",
            "2-records",
            "2-records/items",
            "2-records//00000000.sql",
            "2-records/../00000000.sql",
            "2-records/items/.sql",
            "2-records/items/00000000.txt",
            "2-records/items/0.0.sql",
            "2-records/items/00000000.sql/more",
            "other/items/00000000.sql",
            "/2-records/items/00000000.sql",
        ] {
            assert!(!is_record_file(name), "{name}");
        }
    }

    #[test]
    fn a_file_in_the_place_of_the_folder_is_an_error_and_stays() {
        let folder = Folder::new("file");
        let _db = library(&folder);
        let file = folder.at("backup");
        std::fs::write(&file, "mine").unwrap();
        assert!(is_empty(&file).is_err() && remove_folder(&file).is_err() && folder.back_up().is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"mine");
        assert!(is_empty(&folder.at("none")).unwrap());
        remove_folder(&folder.at("none")).unwrap();
    }

    #[test]
    fn the_error_names_five_damaged_files_and_counts_the_others() {
        let folder = Folder::new("five");
        let _db = library(&folder);
        folder.back_up().unwrap();
        let names: Vec<String> = folder.files().into_keys().filter(|name| is_record_file(name)).collect();
        let error = || library_from_text_files(&folder.at("backup"), &folder.at("again.sqlite")).unwrap_err().to_string();
        for (removed, name) in names.iter().take(7).enumerate() {
            std::fs::remove_file(folder.at("backup").join(name)).unwrap();
            let error = error();
            assert_eq!(names.iter().filter(|name| error.contains(*name)).count(), (removed + 1).min(5), "{error}");
            let more = ["", "", "", "", "", " and 1 more", " and 2 more"][removed];
            assert!(error.ends_with(more) && error.contains(" more") != more.is_empty(), "{error}");
        }
    }

    #[test]
    fn the_check_finds_every_difference() {
        let folder = Folder::new("check");
        let db = library(&folder);
        db.execute_batch("INSERT INTO meta(name, value) VALUES('some', 'text')").unwrap();
        let copy = folder.at("copy.sqlite");
        copy_without_cache_data(&folder.library(), &copy).unwrap();
        // Without the triggers, each line below changes nothing but what it names.
        let plain = RusqliteBackend::open_file(&copy.to_string_lossy()).unwrap();
        for trigger in plain.query_rows("SELECT name FROM sqlite_master WHERE type = 'trigger'", &[]).unwrap() {
            plain.execute_batch(&format!("DROP TRIGGER \"{}\"", trigger.get_str("name").unwrap())).unwrap();
        }
        drop(plain);
        check_same(&copy, &copy).unwrap();
        for sql in [
            "DELETE FROM items WHERE key = 'PAPER007'",
            "UPDATE items SET title = 'title 7' WHERE key = 'PAPER007'",
            "UPDATE items SET rowid = 5000 WHERE key = 'PAPER300'",
            "UPDATE meta SET value = X'74657874' WHERE name = 'some'",
            "INSERT INTO meta(name, value) VALUES('more', '')",
            "UPDATE sqlite_sequence SET seq = seq + 1",
            "DROP TABLE quick_search",
            "DROP INDEX items_added",
        ] {
            let other = folder.at("other.sqlite");
            std::fs::copy(&copy, &other).unwrap();
            let changed = RusqliteBackend::open_file(&other.to_string_lossy()).unwrap();
            changed.execute_batch(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
            drop(changed);
            assert!(check_same(&copy, &other).is_err(), "{sql}");
        }
    }

    #[test]
    fn damaged_files_are_named_and_the_next_backup_repairs_them() {
        let folder = Folder::new("damaged");
        let _db = library(&folder);
        folder.back_up().unwrap();
        let good = folder.files();
        let out = folder.at("again.sqlite");
        std::fs::write(folder.at("backup/2-records/items/00000000.sql"), "INSERT").unwrap();
        std::fs::remove_file(folder.at("backup/3-indexes-and-triggers.sql")).unwrap();
        let error = library_from_text_files(&folder.at("backup"), &out).unwrap_err().to_string();
        assert!(error.contains("2-records/items/00000000.sql (changed)") && error.contains("3-indexes-and-triggers.sql ("), "{error}");
        assert!(!out.exists() && !folder.at("again.sqlite.partial").exists());
        assert_eq!(folder.back_up().unwrap().changed, 2);
        assert_eq!(folder.files(), good);

        let list = std::fs::read_to_string(folder.at("backup/files.txt")).unwrap();
        for (name, text) in [
            ("a line is gone", list.lines().filter(|l| !l.ends_with(TABLES)).map(|l| format!("{l}\n")).collect()),
            ("another place", list.replace("2-records/items/00000000.sql", "../library.sqlite")),
            ("cut off", list[..100].to_owned()),
        ] {
            std::fs::write(folder.at("backup/files.txt"), text).unwrap();
            assert!(library_from_text_files(&folder.at("backup"), &out).is_err(), "{name}");
            assert!(!out.exists(), "{name}");
        }
    }

    #[test]
    fn a_library_is_put_together_only_into_a_new_file_or_a_backup() {
        let folder = Folder::new("out");
        let _db = library(&folder);
        folder.back_up().unwrap();
        let other = folder.at("other.sqlite");
        std::fs::write(&other, "mine").unwrap();
        for out in [&other, &folder.at("library.sqlite")] {
            let before = std::fs::read(out).unwrap();
            assert!(library_from_text_files(&folder.at("backup"), out).is_err());
            assert!(std::fs::read(out).unwrap() == before);
        }
        let out = folder.at("again.sqlite");
        library_from_text_files(&folder.at("backup"), &out).unwrap();
        library_from_text_files(&folder.at("backup"), &out).unwrap();
        assert!(library_from_text_files(&folder.0, &out).is_err(), "not a backup");
    }

    #[test]
    fn the_files_cannot_write_another_file() {
        let folder = Folder::new("attach");
        let _db = library(&folder);
        folder.back_up().unwrap();
        let victim = folder.at("victim.sqlite");
        for sql in [
            format!("ATTACH '{}' AS other; CREATE TABLE other.t(x);", victim.display()),
            format!("COMMIT; VACUUM INTO '{}'; BEGIN;", victim.display()),
        ] {
            let list = std::fs::read_to_string(folder.at("backup/files.txt")).unwrap();
            let old = list.lines().find(|line| line.ends_with(LAST_NUMBERS)).unwrap();
            std::fs::write(folder.at("backup").join(LAST_NUMBERS), &sql).unwrap();
            let new = format!("{}  {LAST_NUMBERS}", sha256_hex(sql.as_bytes()));
            std::fs::write(folder.at("backup/files.txt"), list.replace(old, &new)).unwrap();
            assert!(library_from_text_files(&folder.at("backup"), &folder.at("again.sqlite")).is_err(), "{sql}");
            assert!(!victim.exists(), "{sql}");
        }
    }
}
