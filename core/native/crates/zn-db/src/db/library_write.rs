//! Counts the changes that plugins and assistants make to the library, so that the app can tell them from those of
//! another program. The low 32 bits hold how many write now, the high 32 bits how many changes they finished.

use std::sync::atomic::{AtomicU64, Ordering};

use zn_base::traits::SqlBackend;

/// Counts the start and the end of a change.
pub struct LibraryWrite<'a> {
    count: &'a AtomicU64,
    changed: bool,
}

impl<'a> LibraryWrite<'a> {
    pub fn begin(count: &'a AtomicU64) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self { count, changed: false }
    }

    /// Runs `f` and notes whether it changed any row.
    pub fn watch<B: SqlBackend + ?Sized, T>(write: Option<&mut Self>, db: &B, f: impl FnOnce(&B) -> T) -> T {
        let Some(write) = write else { return f(db) };
        let rows = || {
            let rows = db.query_rows("SELECT total_changes() AS n", &[]).ok()?;
            rows.first()?.get_i64("n")
        };
        let before = rows();
        let result = f(db);
        write.changed = before.is_none() || rows() != before;
        result
    }
}

impl Drop for LibraryWrite<'_> {
    fn drop(&mut self) {
        // One writer fewer and, after a change, one change more.
        let change = if self.changed { 1 << 32 } else { 0_u64 };
        self.count.fetch_add(change.wrapping_sub(1), Ordering::AcqRel);
    }
}
