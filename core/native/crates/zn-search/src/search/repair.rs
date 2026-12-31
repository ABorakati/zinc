//! One check of the whole `search` index per library. Whoever writes an item has to index it, and
//! up to Zinc 0.9.7 some did not, so items were missing or found by their old text.
//!
//! The check compares each row with its item and writes only the ones that differ. The library
//! remembers how far it came, so it goes on where it was stopped and runs only once, also when
//! several programs use the library.

use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};

/// The rowid up to which the items are checked, or [`DONE`].
const POSITION: &str = "search_index_check";
const DONE: &str = "done";

fn save_position(db: &dyn SqlBackend, position: &str) -> CoreResult<()> {
    db.execute(
        "INSERT INTO meta(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
        &[SqlValue::Text(POSITION.to_owned()), SqlValue::Text(position.to_owned())],
    )
    .map(|_| ())
}

/// The index was built from scratch, so there is nothing to check.
pub(super) fn mark_done(db: &dyn SqlBackend) -> CoreResult<()> {
    save_position(db, DONE)
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{Repair, Repaired, is_done, repair};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::time::{Duration, Instant};

    use zn_base::error::CoreError;
    use zn_base::traits::SqlRow;

    use super::*;
    use crate::search::fts::{index_columns, index_item_in_transaction, with_tx};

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
        Ok(position(db)?.as_deref() == Some(DONE))
    }

    /// Checks the items that are not checked yet. Missing ones come first, as they matter most and
    /// are found at once.
    pub fn repair(db: &dyn SqlBackend, program: &impl Repair) -> CoreResult<Repaired> {
        let mut result = Repaired::default();
        let mut saved = position(db)?;
        if saved.as_deref() == Some(DONE) {
            result.finished = true;
            return Ok(result);
        }
        let missing = db.query_rows(
            &format!(
                "SELECT i.key FROM items i
                 WHERE {INDEXED} AND NOT EXISTS (SELECT 1 FROM search s WHERE s.rowid = i.rowid)"
            ),
            &[],
        )?;
        let missing: Vec<String> = missing.iter().filter_map(key_of).collect();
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
                        "SELECT i.rowid AS id, i.key, i.title, i.publication, i.data FROM items i
                         WHERE i.rowid > ? AND {INDEXED} ORDER BY i.rowid LIMIT 1"
                    ),
                    &[SqlValue::Integer(last)],
                )?;
                let Some((row, id)) = rows.first().and_then(|row| Some((row, row.get_i64("id")?))) else {
                    finished = true;
                    break;
                };
                last = id;
                if !is_current(db, row, id)? {
                    outdated.extend(key_of(row));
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

    fn key_of(row: &SqlRow) -> Option<String> {
        row.get_str("key").map(str::to_owned)
    }

    /// Whether `search` holds what it should of the item in `row`.
    fn is_current(db: &dyn SqlBackend, row: &SqlRow, id: i64) -> CoreResult<bool> {
        let expected = index_columns(
            db,
            row.get_str("key").unwrap_or(""),
            row.get_str("title"),
            row.get_str("publication"),
            row.get_str("data").unwrap_or("{}"),
        );
        let Ok(expected) = expected else {
            return Ok(true); // an item with broken data cannot be indexed
        };
        let held = db.query_rows(
            "SELECT title, creators, abstract, publication, tags, notes, fulltext FROM search WHERE rowid = ?",
            &[SqlValue::Integer(id)],
        )?;
        Ok(held.first().is_some_and(|held| {
            expected
                .iter()
                .enumerate()
                .all(|(i, text)| held.at(i).and_then(SqlValue::as_str).unwrap_or("") == text)
        }))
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
                    // No savepoint for each item: FTS5 writes what it holds at every one, which
                    // makes this many times slower.
                    match index_item_in_transaction(db, key) {
                        Ok(()) => result.items += 1,
                        Err(err @ CoreError::Sql(_)) => return Err(err),
                        // One item with broken data must not keep the others out.
                        Err(err) => eprintln!("zn-search: could not index item {key}: {err}"),
                    }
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
        db.execute("DELETE FROM meta WHERE name = 'search_index_check'", &[]).unwrap();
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

    fn position_of(db: &RusqliteBackend) -> String {
        db.query_rows("SELECT value FROM meta WHERE name = 'search_index_check'", &[]).unwrap()[0]
            .get_str("value")
            .unwrap()
            .to_owned()
    }
}
