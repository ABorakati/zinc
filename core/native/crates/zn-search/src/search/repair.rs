//! One check of the whole `search` index per library. Whoever writes an item has to index it, and
//! up to Zinc 0.9.7 some did not, so items were missing or found by their old text.
//!
//! The check compares each row with its item and writes only the ones that differ. The library
//! remembers how far it came, so it goes on where it was stopped and runs only once, also when
//! several programs use the library.
//!
//! A sync saves its changes first and indexes them afterwards ([`IndexLater`]). When it is stopped
//! in between, the next start checks the index once more.

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};

use crate::search::fts::{index_columns, index_item_in_transaction, with_tx};

/// The rowid up to which the items are checked, or [`DONE`].
const POSITION: &str = zn_db::migrations::SEARCH_INDEX_CHECKED;
const DONE: &str = "done";
/// Start of the names under which changes wait to be indexed, one for each [`IndexLater`].
const WAITING: &str = "search_index_waiting:";

fn save_position(db: &dyn SqlBackend, position: &str) -> CoreResult<()> {
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(POSITION.to_owned()), SqlValue::Text(position.to_owned())],
    )
    .map(|_| ())
}

/// The index was built from scratch, so there is nothing to check.
pub(super) fn mark_done(db: &dyn SqlBackend) -> CoreResult<()> {
    forget_waiting(db, &waiting(db)?)?;
    save_position(db, DONE)
}

fn waiting(db: &dyn SqlBackend) -> CoreResult<Vec<String>> {
    let rows = db.query_rows(
        "SELECT name FROM meta WHERE substr(name, 1, length(?1)) = ?1",
        &[SqlValue::Text(WAITING.to_owned())],
    )?;
    Ok(rows.iter().filter_map(|row| row.get_str("name")).map(str::to_owned).collect())
}

fn forget_waiting(db: &dyn SqlBackend, names: &[String]) -> CoreResult<()> {
    for name in names {
        db.execute("DELETE FROM meta WHERE name = ?", &[SqlValue::Text(name.clone())])?;
    }
    Ok(())
}

/// Changes to items that are saved in one transaction and indexed after it, so that the library is
/// not locked for longer.
#[must_use = "the changes have to be indexed"]
pub struct IndexLater {
    name: String,
}

impl IndexLater {
    /// Notes in the library that changes wait to be indexed. For the transaction that makes them.
    pub fn note(db: &dyn SqlBackend) -> CoreResult<Self> {
        let rows = db.query_rows("SELECT lower(hex(randomblob(8))) AS id", &[])?;
        let id = rows.first().and_then(|row| row.get_str("id")).unwrap_or_default();
        let name = format!("{WAITING}{id}");
        db.execute(
            "INSERT INTO meta(name, value) VALUES(?, '')",
            &[SqlValue::Text(name.clone())],
        )?;
        Ok(Self { name })
    }

    /// Indexes the items with `keys`, after the transaction. An item with broken data is left out.
    /// After an error the note stays, and the next start checks the index.
    pub fn index(self, db: &dyn SqlBackend, keys: &[&str]) -> CoreResult<()> {
        /// Items per transaction.
        const BATCH: usize = 20;
        // FTS5 writes what it holds whenever the next row comes before the last one.
        let rows = db.query_rows(
            "SELECT key FROM items WHERE key IN (SELECT value FROM json_each(?)) ORDER BY rowid",
            &[SqlValue::Text(serde_json::to_string(keys)?)],
        )?;
        for batch in rows.chunks(BATCH) {
            // Many changes from a sync are in nothing that is indexed.
            let mut outdated: Vec<String> = Vec::with_capacity(batch.len());
            for row in batch {
                if let Some(root) = root_of(db, key_of(row))?
                    && !outdated.contains(&key_of(&root))
                    && !is_current(db, &root)?
                {
                    outdated.push(key_of(&root));
                }
            }
            if outdated.is_empty() {
                continue;
            }
            #[cfg(not(target_arch = "wasm32"))]
            let started = std::time::Instant::now();
            with_tx(db, || outdated.iter().try_for_each(|key| index_or_skip(db, key).map(|_| ())))?;
            // Others can write for as long as the library was locked. A waiting writer tries again
            // within 100 ms.
            #[cfg(not(target_arch = "wasm32"))]
            std::thread::sleep(started.elapsed().min(std::time::Duration::from_millis(150)));
        }
        forget_waiting(db, std::slice::from_ref(&self.name))
    }
}

/// Indexes one item in the open transaction. `false` when its data is broken, which must not keep
/// the others out.
///
/// Without a savepoint for each item: FTS5 writes what it holds at every one, which can make this
/// many times slower.
fn index_or_skip(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    match index_item_in_transaction(db, key) {
        Ok(()) => Ok(true),
        Err(err @ CoreError::Sql(_)) => Err(err),
        Err(err) => {
            eprintln!("zn-search: could not index item {key}: {err}");
            Ok(false)
        }
    }
}

/// What [`is_current`] and [`root_of`] read of an item.
const COLUMNS: &str = "i.rowid AS id, i.key, i.item_type, i.parent_key, i.title, i.publication, i.data";

/// The top-level item that `key` is indexed with.
fn root_of(db: &dyn SqlBackend, mut key: String) -> CoreResult<Option<SqlRow>> {
    for _ in 0..4 {
        let mut rows = db.query_rows(
            &format!("SELECT {COLUMNS} FROM items i WHERE i.key = ?"),
            &[SqlValue::Text(key)],
        )?;
        let Some(row) = rows.pop() else {
            return Ok(None);
        };
        match row.get_str("parent_key").filter(|parent| !parent.is_empty()) {
            Some(parent) => key = parent.to_owned(),
            None => return Ok(Some(row)),
        }
    }
    Ok(None)
}

fn key_of(row: &SqlRow) -> String {
    row.get_str("key").unwrap_or_default().to_owned()
}

/// Whether `search` holds what it should of the top-level item in `row`.
fn is_current(db: &dyn SqlBackend, row: &SqlRow) -> CoreResult<bool> {
    let id = SqlValue::Integer(row.get_i64("id").unwrap_or(0));
    let held = db.query_rows(
        "SELECT title, creators, abstract, publication, tags, notes, fulltext FROM search WHERE rowid = ?",
        &[id],
    )?;
    let key = key_of(row);
    let indexed = match row.get_str("item_type") {
        Some("note" | "annotation") => false,
        Some("attachment") => !db
            .query_rows("SELECT 1 FROM fulltext WHERE attachment_key = ?", &[SqlValue::Text(key.clone())])?
            .is_empty(),
        _ => true,
    };
    if !indexed {
        return Ok(held.is_empty());
    }
    let expected = index_columns(
        db,
        &key,
        row.get_str("title"),
        row.get_str("publication"),
        row.get_str("data").unwrap_or("{}"),
    );
    let expected = match expected {
        Ok(expected) => expected,
        Err(err @ CoreError::Sql(_)) => return Err(err),
        Err(_) => return Ok(true), // an item with broken data cannot be indexed
    };
    Ok(held.first().is_some_and(|held| {
        expected
            .iter()
            .enumerate()
            .all(|(i, text)| held.at(i).and_then(SqlValue::as_str).unwrap_or("") == text)
    }))
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{Repair, Repaired, is_done, repair};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::time::{Duration, Instant};

    use super::*;

    /// How long the check reads before it pauses.
    const READ_STEP: Duration = Duration::from_millis(50);
    /// How long the check collects items for one transaction. Every few transactions FTS5 merges
    /// parts of its index, which takes up to 2 seconds in a library with much full text, however
    /// little was written. So a few longer transactions hold up others less than many short ones.
    const WRITE_STEP: Duration = Duration::from_millis(200);
    /// The shortest pause after a transaction. A writer that found the library locked tries again
    /// within 100 ms.
    const LET_OTHERS_WRITE: Duration = Duration::from_millis(150);
    /// How often the position is saved while nothing has to be repaired.
    const SAVE_EVERY: Duration = Duration::from_secs(5);

    /// Every item that has a row in `search`.
    const INDEXED: &str = "i.parent_key IS NULL AND (i.item_type NOT IN ('attachment', 'note', 'annotation')
        OR (i.item_type = 'attachment' AND EXISTS (SELECT 1 FROM fulltext f WHERE f.attachment_key = i.key)))";

    /// What the check needs from the program it runs in.
    pub trait Repair {
        /// Held while the check writes.
        type Writing;
        fn begin_write(&self) -> Self::Writing;
        /// Waits. `false` when the check has to stop.
        fn pause(&self, time: Duration) -> bool;
    }

    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub struct Repaired {
        /// Items whose row was missing or outdated.
        pub items: usize,
        /// The whole index is checked.
        pub finished: bool,
    }

    fn position(db: &dyn SqlBackend) -> CoreResult<Option<String>> {
        let rows = db.query_rows(
            "SELECT value FROM meta WHERE name = ?",
            &[SqlValue::Text(POSITION.to_owned())],
        )?;
        Ok(rows.first().and_then(|row| row.get_str("value")).map(str::to_owned))
    }

    pub fn is_done(db: &dyn SqlBackend) -> CoreResult<bool> {
        Ok(position(db)?.as_deref() == Some(DONE) && waiting(db)?.is_empty())
    }

    /// Checks the items that are not checked yet. Missing ones come first, as they matter most and
    /// are found at once.
    pub fn repair(db: &dyn SqlBackend, program: &impl Repair) -> CoreResult<Repaired> {
        let mut result = Repaired::default();
        if is_done(db)? {
            result.finished = true;
            return Ok(result);
        }
        let waiting = waiting(db)?;
        let mut saved = position(db)?;
        if !waiting.is_empty() {
            // Changes of a sync that was stopped can be anywhere.
            let writing = program.begin_write();
            save_position(db, "0")?;
            drop(writing);
            saved = Some("0".to_owned());
        }
        let missing = db.query_rows(
            &format!(
                "SELECT i.key FROM items i
                 WHERE {INDEXED} AND NOT EXISTS (SELECT 1 FROM search s WHERE s.rowid = i.rowid)"
            ),
            &[],
        )?;
        let missing: Vec<String> = missing.iter().map(key_of).collect();
        if !index(db, program, &missing, &mut result)? {
            return Ok(result);
        }
        drop(missing);

        let mut last: i64 = saved.as_deref().and_then(|at| at.parse().ok()).unwrap_or(0);
        let mut saved_at = Instant::now();
        loop {
            let started = Instant::now();
            let mut outdated = Vec::new();
            let mut finished = false;
            while started.elapsed() < READ_STEP {
                let rows = db.query_rows(
                    &format!(
                        "SELECT {COLUMNS} FROM items i
                         WHERE i.rowid > ? AND {INDEXED} ORDER BY i.rowid LIMIT 1"
                    ),
                    &[SqlValue::Integer(last)],
                )?;
                let Some((row, id)) = rows.first().and_then(|row| Some((row, row.get_i64("id")?))) else {
                    finished = true;
                    break;
                };
                last = id;
                if !is_current(db, row)? {
                    outdated.push(key_of(row));
                }
            }
            if !index(db, program, &outdated, &mut result)? {
                return Ok(result);
            }
            if finished || !outdated.is_empty() || saved_at.elapsed() >= SAVE_EVERY {
                let next = if finished { DONE.to_owned() } else { last.to_string() };
                let writing = program.begin_write();
                let moved_by_another = with_tx(db, || {
                    let moved = position(db)? != saved;
                    if !moved {
                        save_position(db, &next)?;
                        if finished {
                            forget_waiting(db, &waiting)?;
                        }
                    }
                    Ok(moved)
                })?;
                drop(writing);
                if moved_by_another {
                    return Ok(result); // another program is at it
                }
                saved = Some(next);
                saved_at = Instant::now();
            }
            if finished {
                result.finished = true;
                return Ok(result);
            }
            // Half of one processor core at most.
            if !program.pause(started.elapsed()) {
                return Ok(result);
            }
        }
    }

    /// Indexes `keys` in short transactions, from what the library holds at that moment. `false`
    /// when the check has to stop.
    fn index(
        db: &dyn SqlBackend,
        program: &impl Repair,
        keys: &[String],
        result: &mut Repaired,
    ) -> CoreResult<bool> {
        let mut keys = keys.iter().peekable();
        while keys.peek().is_some() {
            let writing = program.begin_write();
            let started = Instant::now();
            with_tx(db, || {
                while started.elapsed() < WRITE_STEP
                    && let Some(key) = keys.next()
                {
                    result.items += usize::from(index_or_skip(db, key)?);
                }
                Ok(())
            })?;
            drop(writing);
            // The library is free for at least as long as it was locked.
            if !program.pause(started.elapsed().max(LET_OTHERS_WRITE)) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use zn_db::db::rusqlite_backend::RusqliteBackend;

    use super::*;
    use crate::search::fts::{SearchOpts, rebuild_search_index, remove_item, search_items};

    /// Stops the check after `pauses` pauses, and runs `meanwhile` in each.
    struct Program<F: Fn()> {
        pauses: Cell<usize>,
        meanwhile: F,
    }

    impl<F: Fn()> Repair for Program<F> {
        type Writing = ();
        fn begin_write(&self) {}
        fn pause(&self, _: Duration) -> bool {
            (self.meanwhile)();
            let left = self.pauses.get();
            self.pauses.set(left.saturating_sub(1));
            left > 0
        }
    }

    fn program(pauses: usize) -> Program<impl Fn()> {
        Program { pauses: Cell::new(pauses), meanwhile: || () }
    }

    /// Items `ITEM0001` to `ITEM000<n>`, all indexed, and not checked yet.
    fn library(n: usize) -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for i in 1..=n {
            db.execute(
                "INSERT INTO items(key, item_type, title, data, date_added, date_modified)
                 VALUES(?, 'book', ?, '{}', '2026', '2026')",
                &[SqlValue::Text(format!("ITEM000{i}")), SqlValue::Text(format!("quokka number{i}"))],
            )
            .unwrap();
        }
        rebuild_search_index(&db).unwrap();
        assert!(is_done(&db).unwrap(), "a new index needs no check");
        db.execute("DELETE FROM meta WHERE name = 'search_index_checked'", &[]).unwrap();
        db
    }

    fn found(db: &RusqliteBackend, word: &str) -> i64 {
        search_items(db, word, SearchOpts::default()).unwrap().total
    }

    fn retitle(db: &RusqliteBackend, key: &str, title: &str) {
        db.execute(
            "UPDATE items SET title = ? WHERE key = ?",
            &[SqlValue::Text(title.to_owned()), SqlValue::Text(key.to_owned())],
        )
        .unwrap();
    }

    #[test]
    fn missing_and_outdated_items_are_repaired_once_past_a_broken_one() {
        let db = library(4);
        remove_item(&db, "ITEM0001").unwrap();
        remove_item(&db, "ITEM0002").unwrap();
        db.execute("UPDATE items SET data = 'broken' WHERE key = 'ITEM0001'", &[]).unwrap();
        retitle(&db, "ITEM0003", "wombat");
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, data, date_added, date_modified)
             VALUES('NOTE0001', 'note', 'ITEM0004', '{\"note\":\"<p>numbat</p>\"}', '2026', '2026')",
            &[],
        )
        .unwrap();

        let result = repair(&db, &program(99)).unwrap();
        assert_eq!(result, Repaired { items: 3, finished: true });
        assert_eq!((found(&db, "number2"), found(&db, "wombat"), found(&db, "numbat")), (1, 1, 1));
        assert_eq!((found(&db, "number3"), found(&db, "quokka")), (0, 2), "the old text is gone");

        retitle(&db, "ITEM0004", "bilby");
        assert_eq!(repair(&db, &program(99)).unwrap(), Repaired { items: 0, finished: true });
        assert_eq!(found(&db, "bilby"), 0, "it runs only once");
    }

    #[test]
    fn a_check_that_was_stopped_goes_on_and_leaves_a_good_index_alone() {
        let db = library(3);
        for key in ["ITEM0001", "ITEM0002", "ITEM0003"] {
            remove_item(&db, key).unwrap();
        }
        let stopped = repair(&db, &program(0)).unwrap();
        assert!(!stopped.finished && !is_done(&db).unwrap());
        let mut total = stopped.items;
        for _ in 0..9 {
            let next = repair(&db, &program(1)).unwrap();
            total += next.items;
            if next.finished {
                break;
            }
        }
        assert!(is_done(&db).unwrap());
        assert_eq!((total, found(&db, "quokka")), (3, 3), "no item twice");
    }

    #[test]
    fn a_check_leaves_the_library_to_another_program_that_is_further() {
        let db = library(2);
        retitle(&db, "ITEM0002", "wombat");
        let other = Program { pauses: Cell::new(99), meanwhile: || save_position(&db, "1").unwrap() };
        let result = repair(&db, &other).unwrap();
        assert!(!result.finished);
        assert_eq!(position_of(&db), "1", "its position stays");
    }

    #[test]
    fn a_change_that_was_saved_but_not_indexed_is_found_after_the_next_start() {
        let db = library(2);
        assert!(repair(&db, &program(99)).unwrap().finished);
        let stopped = IndexLater::note(&db).unwrap();
        retitle(&db, "ITEM0001", "wombat");
        drop(stopped);
        // Another sync that ends well must not hide it.
        let later = IndexLater::note(&db).unwrap();
        retitle(&db, "ITEM0002", "numbat");
        later.index(&db, &["ITEM0002"]).unwrap();
        assert_eq!((found(&db, "wombat"), found(&db, "numbat")), (0, 1));

        assert!(!is_done(&db).unwrap());
        assert_eq!(repair(&db, &program(99)).unwrap(), Repaired { items: 1, finished: true });
        assert_eq!(found(&db, "wombat"), 1);
        assert!(is_done(&db).unwrap(), "checked once more, not at every start");
    }

    fn position_of(db: &RusqliteBackend) -> String {
        db.query_rows("SELECT value FROM meta WHERE name = 'search_index_checked'", &[]).unwrap()[0]
            .get_str("value")
            .unwrap()
            .to_owned()
    }
}
