#[cfg(not(target_arch = "wasm32"))]
use std::cell::{Cell, RefCell};
#[cfg(not(target_arch = "wasm32"))]
use std::ffi::{CStr, c_char, c_int};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use rusqlite::{
    Connection, OpenFlags, ToSql, ffi, params_from_iter,
    types::{Assign, ValueRef},
};

#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::{CoreError, CoreResult};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};

#[cfg(not(target_arch = "wasm32"))]
pub struct RusqliteBackend {
    conn: RefCell<Connection>,
    path: String,
    /// Run `PRAGMA optimize` when the connection closes (long-lived file-backed library connections).
    optimize_on_close: bool,
    /// Tracks whether any query/statement actually ran after opening so idle closes never touch `-wal`.
    had_queries: Cell<bool>,
}

#[cfg(not(target_arch = "wasm32"))]
impl RusqliteBackend {
    pub fn open_file(path: &str) -> CoreResult<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(|e| CoreError::Sql(e.to_string()))?;
        register_search_functions(&conn)?;
        Ok(Self {
            conn: RefCell::new(conn),
            path: path.to_owned(),
            optimize_on_close: false,
            had_queries: Cell::new(false),
        })
    }

    pub fn open_readonly(path: &str) -> CoreResult<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| CoreError::Sql(e.to_string()))?;
        register_search_functions(&conn)?;
        let db = Self {
            conn: RefCell::new(conn),
            path: path.to_owned(),
            optimize_on_close: false,
            had_queries: Cell::new(false),
        };
        db.execute_batch("PRAGMA busy_timeout = 2000; PRAGMA cache_size = -8192;")?;
        Ok(db)
    }

    /// From now on, every query fails soon after `stop` is set: for a search whose result nobody wants any more.
    pub fn stop_when(&self, stop: Arc<AtomicBool>) -> CoreResult<()> {
        /// So few that they take about a millisecond even when each reads a whole item.
        const STEPS: c_int = 1000;
        self.conn
            .borrow_mut()
            .progress_handler(STEPS, Some(move || stop.load(Ordering::Relaxed)))
            .map_err(|e| CoreError::Sql(e.to_string()))
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory().map_err(|e| CoreError::Sql(e.to_string()))?;
        register_search_functions(&conn)?;
        Ok(Self {
            conn: RefCell::new(conn),
            path: ":memory:".to_owned(),
            optimize_on_close: false,
            had_queries: Cell::new(false),
        })
    }

    /// Refresh planner statistics on close when this long-lived file-backed connection ran queries.
    ///
    /// Bootstraps `sqlite_stat1` / `sqlite_stat4` once on brand-new libraries that do not have
    /// `sqlite_stat1` yet: creating those system tables for the first time later (during another
    /// connection's `Drop` `PRAGMA optimize;`) bumps the SQLite schema cookie and triggers a
    /// SQLite 3.50 schema-reload error (`no such table: items`) on concurrent connections running
    /// statements with FTS5 triggers. Already-initialized libraries take the read-only fast path
    /// and never write to `-wal` on open.
    fn enable_optimize(&mut self) -> CoreResult<()> {
        if self.path == ":memory:" {
            return Ok(());
        }
        let has_stat1 = !self
            .query_rows(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_stat1'",
                &[],
            )?
            .is_empty();
        if !has_stat1 {
            self.execute_batch("PRAGMA analysis_limit = 400; ANALYZE;")?;
        } else {
            self.execute_batch("PRAGMA analysis_limit = 400;")?;
        }
        self.optimize_on_close = true;
        Ok(())
    }

    /// Opens and migrates a Zinc library database, applying the standard runtime PRAGMAs (`openDb` parity).
    pub fn open_library(path: &str) -> CoreResult<Self> {
        Self::open_library_with_progress(path, &mut |_| {})
    }

    /// Opens and migrates a Zinc library database while reporting migration progress.
    pub fn open_library_with_progress(
        path: &str,
        on_progress: &mut dyn FnMut(crate::migrations::MigrationProgress),
    ) -> CoreResult<Self> {
        #[cfg(not(target_arch = "wasm32"))]
        crate::library_copies::finish_restore(path)?;
        let mut db = if path == ":memory:" {
            Self::open_in_memory()?
        } else {
            Self::open_file(path)?
        };
        db.execute_batch("PRAGMA busy_timeout = 10000;")?;
        crate::migrations::migrate_with_progress(
            &db,
            path,
            crate::migrations::MigrateOptions::default(),
            on_progress,
        )?;
        db.execute_batch(
            "PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON; PRAGMA cache_size = -65536; PRAGMA temp_store = MEMORY; PRAGMA mmap_size = 268435456;",
        )?;
        db.enable_optimize()?;
        db.had_queries.set(false);
        Ok(db)
    }

    /// Opens an already-migrated Zinc library database without re-running migrations or WAL mode switches.
    /// Does not run `PRAGMA optimize` on open or close so short-lived background connections never
    /// write `sqlite_stat1` into `-wal` and trigger false external-change reloads.
    pub fn open_existing(path: &str) -> CoreResult<Self> {
        let db = if path == ":memory:" {
            Self::open_in_memory()?
        } else {
            Self::open_file(path)?
        };
        db.execute_batch(
            "PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON; PRAGMA cache_size = -65536; PRAGMA temp_store = MEMORY; PRAGMA mmap_size = 268435456; PRAGMA analysis_limit = 400;",
        )?;
        Ok(db)
    }

    /// From now on, statements cannot open or write any other file (`ATTACH`, `VACUUM INTO`).
    pub(crate) fn forbid_other_files(&self) -> CoreResult<()> {
        let limit = self.conn.borrow().set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_ATTACHED, 0);
        limit.map(|_| ()).map_err(|e| CoreError::Sql(e.to_string()))
    }

    /// Exports a compact, self-contained SQLite 3 image containing all user metadata tables
    /// (`libraries`, `collections`, `items`, `collection_items`, `item_tags`, `attachments`,
    /// `annotations`, `saved_searches`, `bbt_keys`, `tag_colors`, `view_state`, and the `item_ident`
    /// identifier index) without the large `change_log`, `fulltext`, or `sync_base` history tables.
    ///
    /// Uses an in-memory migrated SQLite DB + `VACUUM INTO` to produce a single rollback-journal
    /// database file suitable for `sqlite3_deserialize` in `zn-gpui-web`.
    pub fn export_metadata_snapshot(source: &dyn SqlBackend) -> CoreResult<Vec<u8>> {
        const METADATA_TABLES: &[&str] = &[
            "libraries",
            "collections",
            "items",
            "collection_items",
            "item_tags",
            "attachments",
            "annotations",
            "saved_searches",
            "bbt_keys",
            "tag_colors",
            "view_state",
            "item_ident",
        ];

        // Index identifiers once so the snapshot ships a ready `item_ident`. A source that cannot
        // be written (read-only) leaves it empty and the snapshot backfills on its first lookup.
        let ident_ready = crate::db::item_ident::sync_item_ident(source).is_ok();

        let dest = Self::open_library(":memory:")?;
        crate::db::item_ident::ensure_item_ident_schema(&dest)?;
        dest.execute_batch("PRAGMA foreign_keys = OFF;")?;

        // Drop all triggers before bulk copy so inserting 100k+ tags/items does not fire
        // per-row FTS5/change_log triggers; the search indexes are copied (or rebuilt) once and
        // the triggers are restored afterwards.
        let trigger_defs: Vec<(String, String)> = dest
            .query_rows(
                "SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND sql IS NOT NULL",
                &[],
            )?
            .into_iter()
            .filter_map(|r| {
                Some((
                    r.get_str("name")?.to_owned(),
                    r.get_str("sql")?.to_owned(),
                ))
            })
            .collect();
        for (name, _) in &trigger_defs {
            dest.execute(&format!("DROP TRIGGER IF EXISTS \"{name}\""), &[])?;
        }

        // A file-backed source is copied set-based inside SQLite (`ATTACH` + `INSERT .. SELECT`);
        // an in-memory or foreign backend falls back to copying rows through `SqlBackend`.
        let attached = dest.attach_source_file(source);

        dest.execute_batch("BEGIN IMMEDIATE;")?;
        let copy_res = (|| -> CoreResult<()> {
            for &table in METADATA_TABLES {
                if attached {
                    dest.copy_table_attached(table)?;
                } else {
                    dest.copy_table_rows(source, table)?;
                }
            }

            // Drop the large all-fields trigram table (`quick_all`, ~54 MiB on 7k items) from the
            // transient browser snapshot: `zn-db` checks `has_quick_all()` at query time and falls
            // back cleanly to `LIKE`, while `quick_search` and `tag_trigram` stay fast and compact.
            dest.execute("DROP TABLE IF EXISTS quick_all", &[])?;
            // The attached copy keeps `items.rowid`, so the source's trigram indexes carry over
            // as they are; otherwise rebuild them from the copied rows.
            if !(attached && dest.copy_search_indexes_attached()) {
                crate::migrations::rebuild_quick_index(&dest)?;
                crate::migrations::rebuild_tag_trigram(&dest)?;
            }
            if ident_ready {
                crate::db::item_ident::record_item_ident_state(&dest)?;
            }
            Ok(())
        })();

        match copy_res {
            Ok(()) => {
                for (name, sql) in &trigger_defs {
                    if name.starts_with("quick_all_") {
                        continue;
                    }
                    dest.execute_batch(sql)?;
                }
                dest.execute_batch("COMMIT; PRAGMA foreign_keys = ON;")?;
            }
            Err(err) => {
                let _ = dest.execute_batch("ROLLBACK;");
                return Err(err);
            }
        }
        if attached {
            // Release the source file before the snapshot is vacuumed out of `main`.
            let _ = dest.execute_batch("DETACH DATABASE src;");
        }

        // Write a clean, single-file rollback-journal SQLite image via VACUUM INTO.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_path = std::env::temp_dir().join(format!(
            "zn-meta-snap-{}-{nanos}-{seq}.sqlite",
            std::process::id()
        ));
        let tmp_str = tmp_path.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&tmp_path);

        let vacuum_res = {
            let conn = dest.conn.borrow();
            conn.execute("VACUUM INTO ?1", [&tmp_str])
                .map_err(|e| CoreError::Sql(e.to_string()))
        };
        let bytes = match vacuum_res {
            Ok(_) => std::fs::read(&tmp_path).map_err(|e| CoreError::Io(e.to_string())),
            Err(e) => Err(e),
        };
        let _ = std::fs::remove_file(&tmp_path);
        bytes
    }

    /// Attach the file behind `source`'s `main` database as schema `src`. `false` when `source`
    /// is in-memory, not a file, or the attach fails.
    fn attach_source_file(&self, source: &dyn SqlBackend) -> bool {
        let Ok(rows) = source.query_rows("PRAGMA database_list", &[]) else {
            return false;
        };
        let Some(file) = rows
            .iter()
            .find(|r| r.get_str("name") == Some("main"))
            .and_then(|r| r.get_str("file"))
            .filter(|f| !f.is_empty())
        else {
            return false;
        };
        self.execute("ATTACH DATABASE ? AS src", &[SqlValue::Text(file.to_owned())])
            .is_ok()
    }

    /// Replace `main.<table>` with the columns it shares with `src.<table>` in one statement.
    fn copy_table_attached(&self, table: &str) -> CoreResult<()> {
        let src_cols = pragma_columns(self, "src", table)?;
        if src_cols.is_empty() {
            return Ok(());
        }
        let dst_cols = pragma_columns(self, "main", table)?;
        let shared: Vec<String> = src_cols
            .into_iter()
            .filter(|c| dst_cols.contains(c))
            .collect();
        if shared.is_empty() {
            return Ok(());
        }
        // Clear any default seed row (e.g. libraries id=1) before copying exact source rows.
        self.execute(&format!("DELETE FROM main.\"{table}\""), &[])?;
        let col_list = shared
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", ");
        // `items` keeps its rowids: the trigram indexes address items by rowid.
        let cols = if table == "items" {
            format!("rowid, {col_list}")
        } else {
            col_list
        };
        self.execute_batch(&format!(
            "INSERT OR REPLACE INTO main.\"{table}\" ({cols}) SELECT {cols} FROM src.\"{table}\""
        ))
    }

    /// Copy `quick_search` and `tag_trigram` from `src` as they are. Returns `false` (leaving the
    /// destination empty) when `src` lacks them or the copy fails, so the caller rebuilds.
    fn copy_search_indexes_attached(&self) -> bool {
        let present = |name: &str| {
            self.query_rows(
                "SELECT 1 AS n FROM src.sqlite_master WHERE name = ?",
                &[SqlValue::Text(name.to_owned())],
            )
            .is_ok_and(|rows| !rows.is_empty())
        };
        if !(present("quick_search") && present("tag_trigram") && present("tag_trigram_ids")) {
            return false;
        }
        let copied = self.execute_batch(
            "SAVEPOINT search_copy;
             DELETE FROM main.quick_search;
             INSERT INTO main.quick_search(rowid, b) SELECT rowid, b FROM src.quick_search;
             DELETE FROM main.tag_trigram;
             DELETE FROM main.tag_trigram_ids;
             INSERT INTO main.tag_trigram_ids(id, tag) SELECT id, tag FROM src.tag_trigram_ids;
             INSERT INTO main.tag_trigram(rowid, tag) SELECT rowid, tag FROM src.tag_trigram;
             RELEASE search_copy;",
        );
        if copied.is_err() {
            let _ = self.execute_batch("ROLLBACK TO search_copy; RELEASE search_copy;");
            return false;
        }
        true
    }

    /// Row-by-row copy of the columns `source` and `self` share for `table`.
    fn copy_table_rows(&self, source: &dyn SqlBackend, table: &str) -> CoreResult<()> {
        let src_cols = pragma_columns(source, "main", table)?;
        if src_cols.is_empty() {
            return Ok(());
        }
        let dst_cols = pragma_columns(self, "main", table)?;
        if dst_cols.is_empty() {
            return Ok(());
        }
        let shared: Vec<String> = src_cols
            .into_iter()
            .filter(|c| dst_cols.contains(c))
            .collect();
        if shared.is_empty() {
            return Ok(());
        }

        // Clear any default seed row (e.g. libraries id=1) before copying exact source rows.
        self.execute(&format!("DELETE FROM \"{table}\""), &[])?;

        let col_list = shared
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = vec!["?"; shared.len()].join(", ");
        let select_sql = format!("SELECT {col_list} FROM \"{table}\"");
        let insert_sql =
            format!("INSERT OR REPLACE INTO \"{table}\" ({col_list}) VALUES ({placeholders})");

        let rows = source.query_rows(&select_sql, &[])?;
        if rows.is_empty() {
            return Ok(());
        }

        let conn = self.conn.borrow();
        let mut stmt = conn
            .prepare(&insert_sql)
            .map_err(|e| CoreError::Sql(e.to_string()))?;
        for row in rows {
            let vals: Vec<SqlValue> = shared
                .iter()
                .map(|c| row.get(c).cloned().unwrap_or(SqlValue::Null))
                .collect();
            stmt.execute(params_from_iter(vals.iter().map(SqlValueRef)))
                .map_err(|e| CoreError::Sql(e.to_string()))?;
        }
        Ok(())
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

/// Carry-free SWAR check (`TC3b`): returns `true` iff all 4 bytes are ASCII digits `'0'..='9'`.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn is_4_ascii_digits_swar(b: &[u8; 4]) -> bool {
    let w = u32::from_le_bytes(*b);
    let lo = w.wrapping_sub(0x3030_3030);
    let hi = w.wrapping_add(0x4646_4646);
    ((lo | hi) & 0x8080_8080) == 0
}

/// Zero-allocation SIMD ASCII case-insensitive substring search (`TC3a`).
///
/// Matches ASCII `A..=Z`/`a..=z` case-insensitively and all other bytes (including UTF-8 lead and
/// continuation bytes `>= 0x80` and SQLite `LIKE` wildcards `%`, `_`, `\`) literally.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn ascii_icontains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let b0_lo = needle[0].to_ascii_lowercase();
    let b0_hi = needle[0].to_ascii_uppercase();
    if needle.len() == 1 {
        return if b0_lo == b0_hi {
            memchr::memchr(b0_lo, haystack).is_some()
        } else {
            memchr::memchr2(b0_lo, b0_hi, haystack).is_some()
        };
    }
    let last_off = needle.len() - 1;
    let last_byte = needle[last_off];
    let mid_needle = &needle[1..last_off];
    let search = &haystack[..=haystack.len() - needle.len()];
    if b0_lo == b0_hi {
        for pos in memchr::memchr_iter(b0_lo, search) {
            if haystack[pos + last_off].eq_ignore_ascii_case(&last_byte)
                && haystack[pos + 1..pos + last_off].eq_ignore_ascii_case(mid_needle)
            {
                return true;
            }
        }
    } else {
        for pos in memchr::memchr2_iter(b0_lo, b0_hi, search) {
            if haystack[pos + last_off].eq_ignore_ascii_case(&last_byte)
                && haystack[pos + 1..pos + last_off].eq_ignore_ascii_case(mid_needle)
            {
                return true;
            }
        }
    }
    false
}

/// Extracts the normalized ISO date prefix (`YYYY-MM-DD`, `YYYY-MM`, or optionally exact `YYYY`)
/// matching `zn_search::searches::eval::norm_date`'s SQLite `GLOB` chain bit-for-bit.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn iso_date_prefix(b: &[u8], allow_exact_year: bool) -> Option<&[u8]> {
    if b.len() >= 4 {
        let year = [b[0], b[1], b[2], b[3]];
        if is_4_ascii_digits_swar(&year) {
            if b.len() >= 7 && b[4] == b'-' && b[5].is_ascii_digit() && b[6].is_ascii_digit() {
                if b.len() >= 10
                    && b[7] == b'-'
                    && b[8].is_ascii_digit()
                    && b[9].is_ascii_digit()
                {
                    return Some(&b[..10]);
                }
                return Some(&b[..7]);
            }
            if allow_exact_year && b.len() == 4 {
                return Some(b);
            }
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn value_as_utf8_bytes<'a>(val: *mut ffi::sqlite3_value) -> Option<&'a [u8]> {
    if val.is_null() {
        return None;
    }
    // SAFETY: `val` is a non-null `sqlite3_value` owned by SQLite for the duration of this callback.
    let ty = unsafe { ffi::sqlite3_value_type(val) };
    if ty == ffi::SQLITE_NULL {
        return None;
    }
    // SAFETY: `sqlite3_value_text` converts non-NULL values to UTF-8 using SQLite's own `CAST(... AS TEXT)`
    // semantics; calling `sqlite3_value_bytes` immediately afterward reads its UTF-8 byte length without
    // changing the encoding or invalidating `ptr`.
    let (ptr, len) = unsafe { (ffi::sqlite3_value_text(val), ffi::sqlite3_value_bytes(val)) };
    if ptr.is_null() || len <= 0 {
        return Some(&[]);
    }
    // SAFETY: `ptr` is non-null and valid for `len` bytes until the scalar callback returns.
    let slice = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    Some(slice)
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn set_result_text_bytes(ctx: *mut ffi::sqlite3_context, bytes: &[u8]) {
    if bytes.is_empty() {
        // SAFETY: `c""` is a valid static NUL-terminated buffer and length 0 with `SQLITE_STATIC` is valid.
        unsafe {
            ffi::sqlite3_result_text(ctx, c"".as_ptr(), 0, ffi::SQLITE_STATIC());
        }
        return;
    }
    let Ok(len) = c_int::try_from(bytes.len()) else {
        // SAFETY: `ctx` is a valid SQLite function context.
        unsafe {
            ffi::sqlite3_result_error_toobig(ctx);
        }
        return;
    };
    // SAFETY: `bytes.as_ptr()` is valid for `len` bytes and `SQLITE_TRANSIENT` instructs SQLite to copy it.
    unsafe {
        ffi::sqlite3_result_text(
            ctx,
            bytes.as_ptr().cast::<c_char>(),
            len,
            ffi::SQLITE_TRANSIENT(),
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
unsafe extern "C" fn sql_zn_icontains(
    ctx: *mut ffi::sqlite3_context,
    argc: c_int,
    argv: *mut *mut ffi::sqlite3_value,
) {
    if argc != 2 || argv.is_null() {
        // SAFETY: `ctx` is a valid SQLite function context.
        unsafe { ffi::sqlite3_result_null(ctx) };
        return;
    }
    // SAFETY: SQLite guarantees `argv` points to `argc` (2) valid `sqlite3_value` pointers.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    // SAFETY: `args[0]` is a valid `sqlite3_value` for the duration of this callback.
    let haystack = unsafe { value_as_utf8_bytes(args[0]) };
    let Some(haystack) = haystack else {
        // SAFETY: `ctx` is a valid SQLite function context.
        unsafe { ffi::sqlite3_result_null(ctx) };
        return;
    };
    // SAFETY: `args[1]` is a valid `sqlite3_value` for the duration of this callback.
    let needle = unsafe { value_as_utf8_bytes(args[1]) };
    let Some(needle) = needle else {
        // SAFETY: `ctx` is a valid SQLite function context.
        unsafe { ffi::sqlite3_result_null(ctx) };
        return;
    };
    let hit = i64::from(ascii_icontains(haystack, needle));
    // SAFETY: `ctx` is a valid SQLite function context.
    unsafe { ffi::sqlite3_result_int64(ctx, hit) };
}

#[cfg(not(target_arch = "wasm32"))]
unsafe extern "C" fn sql_zn_iso_date(
    ctx: *mut ffi::sqlite3_context,
    argc: c_int,
    argv: *mut *mut ffi::sqlite3_value,
) {
    if argc != 1 || argv.is_null() {
        // SAFETY: `ctx` is a valid SQLite function context.
        unsafe { ffi::sqlite3_result_null(ctx) };
        return;
    }
    // SAFETY: SQLite guarantees `argv` points to `argc` (1) valid `sqlite3_value` pointer.
    let args = unsafe { std::slice::from_raw_parts(argv, 1) };
    // SAFETY: `args[0]` is a valid `sqlite3_value` for the duration of this callback.
    let raw = unsafe { value_as_utf8_bytes(args[0]) };
    let Some(raw) = raw else {
        // SAFETY: `ctx` is a valid SQLite function context.
        unsafe { ffi::sqlite3_result_null(ctx) };
        return;
    };
    match iso_date_prefix(raw, true) {
        Some(prefix) => {
            // SAFETY: `ctx` is valid and `prefix` is a valid ASCII UTF-8 byte slice.
            unsafe { set_result_text_bytes(ctx, prefix) };
        }
        None => {
            // SAFETY: `ctx` is a valid SQLite function context.
            unsafe { ffi::sqlite3_result_null(ctx) };
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
unsafe extern "C" fn sql_zn_iso_date_fb(
    ctx: *mut ffi::sqlite3_context,
    argc: c_int,
    argv: *mut *mut ffi::sqlite3_value,
) {
    if argc != 2 || argv.is_null() {
        // SAFETY: `ctx` is a valid SQLite function context.
        unsafe { ffi::sqlite3_result_null(ctx) };
        return;
    }
    // SAFETY: SQLite guarantees `argv` points to `argc` (2) valid `sqlite3_value` pointers.
    let args = unsafe { std::slice::from_raw_parts(argv, 2) };
    // SAFETY: `args[0]` is a valid `sqlite3_value` for the duration of this callback.
    let raw = unsafe { value_as_utf8_bytes(args[0]) };
    if let Some(raw) = raw
        && let Some(prefix) = iso_date_prefix(raw, false)
    {
        // SAFETY: `ctx` is valid and `prefix` is a valid ASCII UTF-8 byte slice.
        unsafe { set_result_text_bytes(ctx, prefix) };
        return;
    }
    // SAFETY: `args[1]` is a valid `sqlite3_value` for the duration of this callback.
    let fb = unsafe { value_as_utf8_bytes(args[1]) };
    match fb {
        Some(fb) => {
            // SAFETY: `ctx` is valid and `fb` is a valid UTF-8 byte slice from SQLite's text conversion.
            unsafe { set_result_text_bytes(ctx, fb) };
        }
        None => {
            // SAFETY: `ctx` is a valid SQLite function context.
            unsafe { ffi::sqlite3_result_null(ctx) };
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn register_scalar_fn(
    conn: &Connection,
    name: &CStr,
    n_arg: c_int,
    func: unsafe extern "C" fn(*mut ffi::sqlite3_context, c_int, *mut *mut ffi::sqlite3_value),
) -> CoreResult<()> {
    let flags = ffi::SQLITE_UTF8 | ffi::SQLITE_DETERMINISTIC | ffi::SQLITE_INNOCUOUS;
    // SAFETY: `conn.handle()` returns the live `sqlite3*` for the open connection; `name` is a
    // NUL-terminated C string; `func` is a stateless `extern "C"` callback that cannot unwind.
    let rc = unsafe {
        ffi::sqlite3_create_function_v2(
            conn.handle(),
            name.as_ptr(),
            n_arg,
            flags,
            std::ptr::null_mut(),
            Some(func),
            None,
            None,
            None,
        )
    };
    if rc != ffi::SQLITE_OK {
        return Err(CoreError::Sql(format!(
            "failed to register SQLite scalar function {}: error code {rc}",
            name.to_string_lossy()
        )));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn register_search_functions(conn: &Connection) -> CoreResult<()> {
    register_scalar_fn(conn, c"zn_icontains", 2, sql_zn_icontains)?;
    register_scalar_fn(conn, c"zn_iso_date", 1, sql_zn_iso_date)?;
    register_scalar_fn(conn, c"zn_iso_date_fb", 2, sql_zn_iso_date_fb)?;
    Ok(())
}

/// Column names of `schema.table` (empty when the table does not exist), so schema drift between
/// source and destination never causes failures.
#[cfg(not(target_arch = "wasm32"))]
fn pragma_columns(backend: &dyn SqlBackend, schema: &str, table: &str) -> CoreResult<Vec<String>> {
    let rows = backend.query_rows(&format!("PRAGMA {schema}.table_info(\"{table}\")"), &[])?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.get_str("name").map(str::to_owned))
        .collect())
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for RusqliteBackend {
    fn drop(&mut self) {
        if self.optimize_on_close && self.had_queries.get() {
            // Best effort: never wait for a lock or fail a close over refreshed query statistics.
            let _ = self.conn.get_mut().execute_batch(
                "PRAGMA busy_timeout = 0; PRAGMA analysis_limit = 400; PRAGMA optimize;",
            );
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct SqlValueRef<'a>(&'a SqlValue);

#[cfg(not(target_arch = "wasm32"))]
impl ToSql for SqlValueRef<'_> {
    fn to_sql(&self, a: Assign<'_>) -> rusqlite::Result<()> {
        let vr = match self.0 {
            SqlValue::Null => ValueRef::Null,
            SqlValue::Integer(i) => ValueRef::Integer(*i),
            SqlValue::Real(f) => ValueRef::Real(*f),
            SqlValue::Text(s) => ValueRef::Text(s.as_bytes()),
            SqlValue::Blob(b) => ValueRef::Blob(b.as_slice()),
        };
        vr.to_sql(a)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn from_value_ref(v: ValueRef<'_>) -> SqlValue {
    match v {
        ValueRef::Null => SqlValue::Null,
        ValueRef::Integer(i) => SqlValue::Integer(i),
        ValueRef::Real(f) => SqlValue::Real(f),
        ValueRef::Text(bytes) => SqlValue::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(b) => SqlValue::Blob(b.to_vec()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl SqlBackend for RusqliteBackend {
    fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        self.had_queries.set(true);
        let conn = self.conn.borrow();
        let mut stmt = conn
            .prepare_cached(sql)
            .map_err(|e| CoreError::Sql(e.to_string()))?;
        let col_names: Arc<[String]> = stmt
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let col_count = col_names.len();
        let rows = stmt
            .query_map(params_from_iter(params.iter().map(SqlValueRef)), |row| {
                let mut values = Vec::with_capacity(col_count);
                for i in 0..col_count {
                    values.push(from_value_ref(row.get_ref(i)?));
                }
                Ok(SqlRow::new(Arc::clone(&col_names), values))
            })
            .map_err(|e| CoreError::Sql(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| CoreError::Sql(e.to_string()))?);
        }
        Ok(out)
    }

    fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
        self.had_queries.set(true);
        let conn = self.conn.borrow();
        let mut stmt = conn
            .prepare_cached(sql)
            .map_err(|e| CoreError::Sql(e.to_string()))?;
        stmt.execute(params_from_iter(params.iter().map(SqlValueRef)))
            .map_err(|e| CoreError::Sql(e.to_string()))
    }

    fn execute_batch(&self, sql: &str) -> CoreResult<()> {
        let conn = self.conn.borrow();
        conn.execute_batch(sql).map_err(|e| CoreError::Sql(e.to_string()))
    }

    fn last_insert_rowid(&self) -> CoreResult<i64> {
        Ok(self.conn.borrow().last_insert_rowid())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn a_query_ends_early_once_its_stop_is_set() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        db.stop_when(Arc::clone(&stop)).unwrap();
        let count = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000) SELECT count(*) AS c FROM n";
        assert_eq!(db.query_rows(count, &[]).unwrap()[0].get_i64("c"), Some(100_000));
        stop.store(true, Ordering::Relaxed);
        assert!(db.query_rows(count, &[]).is_err());
    }

    #[test]
    fn query_rows_shares_column_names_and_binds_params_without_cloning() {
        let db = RusqliteBackend::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE t (id INTEGER, score REAL, label TEXT, raw BLOB, empty TEXT);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO t VALUES (?, ?, ?, ?, ?)",
            &[
                SqlValue::Integer(1),
                SqlValue::Real(2.5),
                SqlValue::Text("alpha".to_owned()),
                SqlValue::Blob(vec![10, 20, 30]),
                SqlValue::Null,
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO t VALUES (?, ?, ?, ?, ?)",
            &[
                SqlValue::Integer(2),
                SqlValue::Real(4.5),
                SqlValue::Text("beta".to_owned()),
                SqlValue::Blob(vec![40, 50]),
                SqlValue::Null,
            ],
        )
        .unwrap();

        let rows = db
            .query_rows(
                "SELECT id, score, label, raw, empty FROM t WHERE label IN (?, ?) ORDER BY id",
                &[
                    SqlValue::Text("alpha".to_owned()),
                    SqlValue::Text("beta".to_owned()),
                ],
            )
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(std::ptr::eq(
            rows[0].names().as_ptr(),
            rows[1].names().as_ptr()
        ));
        assert_eq!(rows[0].get_i64("id"), Some(1));
        assert_eq!(rows[0].get_f64("score"), Some(2.5));
        assert_eq!(rows[0].get_str("label"), Some("alpha"));
        assert_eq!(rows[0].get_blob("raw"), Some(&[10u8, 20, 30][..]));
        assert_eq!(rows[0].get("empty"), Some(&SqlValue::Null));
        assert_eq!(rows[1].get_i64("id"), Some(2));
        assert_eq!(rows[1].get_str("label"), Some("beta"));
    }

    #[test]
    fn export_metadata_snapshot_copies_library_rows_and_strips_change_log() {
        let src = RusqliteBackend::open_library(":memory:").unwrap();
        src.execute(
            "INSERT INTO collections (key, name, parent_key, library_id) VALUES ('COLSNAP1', 'Clinical Trials', NULL, 1)",
            &[],
        )
        .unwrap();
        src.execute(
            "INSERT INTO items (key, item_type, data, library_id, date_added, date_modified) VALUES ('ITMSNAP1', 'journalArticle', '{\"key\":\"ITMSNAP1\",\"itemType\":\"journalArticle\",\"title\":\"Snapshot Verification Paper\",\"date\":\"2026\"}', 1, '2026-12-11T00:00:00Z', '2026-12-11T00:00:00Z')",
            &[],
        )
        .unwrap();
        src.execute(
            "INSERT INTO collection_items (collection_key, item_key) VALUES ('COLSNAP1', 'ITMSNAP1')",
            &[],
        )
        .unwrap();
        src.execute(
            "INSERT INTO item_tags (item_key, tag) VALUES ('ITMSNAP1', 'hepatology')",
            &[],
        )
        .unwrap();

        let bytes = RusqliteBackend::export_metadata_snapshot(&src).unwrap();
        assert!(bytes.starts_with(b"SQLite format 3\0"));

        let tmp = std::env::temp_dir().join(format!(
            "zinc-snap-verify-{}.sqlite",
            std::process::id()
        ));
        std::fs::write(&tmp, &bytes).unwrap();
        let reopened = RusqliteBackend::open_existing(tmp.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(&tmp);

        let items = reopened
            .query_rows("SELECT key, item_type FROM items WHERE key = 'ITMSNAP1'", &[])
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].get_str("item_type"), Some("journalArticle"));

        let cols = reopened
            .query_rows("SELECT name FROM collections WHERE key = 'COLSNAP1'", &[])
            .unwrap();
        assert_eq!(cols.len(), 1);
        assert_eq!(cols[0].get_str("name"), Some("Clinical Trials"));

        let tags = reopened
            .query_rows("SELECT tag FROM item_tags WHERE item_key = 'ITMSNAP1'", &[])
            .unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].get_str("tag"), Some("hepatology"));

        let changelog = reopened
            .query_rows("SELECT count(*) AS n FROM change_log", &[])
            .unwrap();
        assert_eq!(changelog[0].get_i64("n"), Some(0));
    }

    fn temp_db_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("zinc-{tag}-{}-{nanos}.sqlite", std::process::id()))
    }

    fn remove_db_files(path: &std::path::Path) {
        for suffix in ["", "-wal", "-shm"] {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(name));
        }
    }

    fn insert_snapshot_item(db: &RusqliteBackend, key: &str, title: &str, doi: &str) {
        let data = serde_json::json!({
            "key": key,
            "itemType": "journalArticle",
            "title": title,
            "DOI": doi,
        });
        db.execute(
            "INSERT INTO items (key, item_type, title, data, library_id, date_added, date_modified) VALUES (?, 'journalArticle', ?, ?, 1, '2026-12-11T00:00:00Z', '2026-12-11T00:00:00Z')",
            &[
                SqlValue::Text(key.to_owned()),
                SqlValue::Text(title.to_owned()),
                SqlValue::Text(data.to_string()),
            ],
        )
        .unwrap();
    }

    /// Open a snapshot image as a writable database; the caller removes the file when done
    /// (SQLite refuses writes to a database file unlinked while open).
    fn reopen_snapshot(bytes: &[u8], tag: &str) -> (RusqliteBackend, std::path::PathBuf) {
        let path = temp_db_path(tag);
        std::fs::write(&path, bytes).unwrap();
        let db = RusqliteBackend::open_existing(path.to_str().unwrap()).unwrap();
        (db, path)
    }

    fn rowids(db: &RusqliteBackend) -> Vec<(String, i64)> {
        db.query_rows("SELECT key, rowid AS rid FROM items ORDER BY key", &[])
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.get_str("key").unwrap_or("").to_owned(),
                    r.get_i64("rid").unwrap_or(-1),
                )
            })
            .collect()
    }

    fn assert_snapshot_carries_search_and_ident_state(snap: &RusqliteBackend) {
        use crate::db::item_ident::sync_item_ident;
        use crate::db::items::{LookupItemQuery, lookup_existing_item};

        let alpha_rowid = snap
            .query_rows("SELECT rowid AS rid FROM items WHERE key = 'ITMSNAP1'", &[])
            .unwrap()[0]
            .get_i64("rid");
        let quick = snap
            .query_rows(
                "SELECT rowid AS rid FROM quick_search WHERE quick_search MATCH 'Verification'",
                &[],
            )
            .unwrap();
        assert_eq!(quick.len(), 1);
        assert_eq!(quick[0].get_i64("rid"), alpha_rowid);

        let tags = snap
            .query_rows("SELECT tag FROM tag_trigram WHERE tag_trigram MATCH 'hepat'", &[])
            .unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].get_str("tag"), Some("hepatology"));

        let ident = snap
            .query_rows(
                "SELECT item_key FROM item_ident WHERE kind = 'doi' AND value = '10.1000/beta.2'",
                &[],
            )
            .unwrap();
        assert_eq!(ident.len(), 1);
        assert_eq!(ident[0].get_str("item_key"), Some("ITMSNAP2"));

        // The recorded index position makes the first sync in the snapshot a no-op: a sentinel
        // row that a rebuild would erase survives it.
        snap.execute(
            "INSERT INTO item_ident(library_id, kind, value, item_key) VALUES (1, 'doi', '10.9/sentinel', 'SENTINEL')",
            &[],
        )
        .unwrap();
        sync_item_ident(snap).unwrap();
        let sentinel = snap
            .query_rows("SELECT 1 AS n FROM item_ident WHERE item_key = 'SENTINEL'", &[])
            .unwrap();
        assert_eq!(sentinel.len(), 1);

        let hit = lookup_existing_item(
            snap,
            &LookupItemQuery {
                doi: Some("https://doi.org/10.1000/ALPHA.1"),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(hit.key, "ITMSNAP1");
    }

    #[test]
    fn export_metadata_snapshot_from_a_file_source_keeps_rowids_search_indexes_and_ident_state() {
        let src_path = temp_db_path("snap-src");
        let src = RusqliteBackend::open_library(src_path.to_str().unwrap()).unwrap();
        insert_snapshot_item(&src, "ITMSNAP1", "Alpha Verification Paper", "10.1000/alpha.1");
        insert_snapshot_item(&src, "ITMSNAP2", "Beta Cohort Study", "10.1000/beta.2");
        src.execute(
            "INSERT INTO item_tags (item_key, tag) VALUES ('ITMSNAP1', 'hepatology')",
            &[],
        )
        .unwrap();

        let bytes = RusqliteBackend::export_metadata_snapshot(&src).unwrap();
        assert!(bytes.starts_with(b"SQLite format 3\0"));
        let (snap, snap_path) = reopen_snapshot(&bytes, "snap-file");

        assert_eq!(rowids(&snap), rowids(&src));
        assert_snapshot_carries_search_and_ident_state(&snap);

        drop(snap);
        drop(src);
        remove_db_files(&snap_path);
        remove_db_files(&src_path);
    }

    #[test]
    fn export_metadata_snapshot_from_an_in_memory_source_carries_the_same_state() {
        let src = RusqliteBackend::open_library(":memory:").unwrap();
        insert_snapshot_item(&src, "ITMSNAP1", "Alpha Verification Paper", "10.1000/alpha.1");
        insert_snapshot_item(&src, "ITMSNAP2", "Beta Cohort Study", "10.1000/beta.2");
        src.execute(
            "INSERT INTO item_tags (item_key, tag) VALUES ('ITMSNAP1', 'hepatology')",
            &[],
        )
        .unwrap();

        let bytes = RusqliteBackend::export_metadata_snapshot(&src).unwrap();
        let (snap, snap_path) = reopen_snapshot(&bytes, "snap-mem");
        assert_snapshot_carries_search_and_ident_state(&snap);
        drop(snap);
        remove_db_files(&snap_path);
    }

    #[test]
    fn file_backed_connections_optimize_on_close_without_error() {
        let path = temp_db_path("optimize");
        {
            let db = RusqliteBackend::open_library(path.to_str().unwrap()).unwrap();
            insert_snapshot_item(&db, "ITMSNAP1", "Alpha Verification Paper", "10.1000/alpha.1");
        }
        let db = RusqliteBackend::open_existing(path.to_str().unwrap()).unwrap();
        let rows = db.query_rows("SELECT count(*) AS n FROM items", &[]).unwrap();
        assert_eq!(rows[0].get_i64("n"), Some(1));
        drop(db);
        remove_db_files(&path);
    }

    #[test]
    fn concurrent_connection_update_survives_other_connection_optimize_on_close() {
        let path = temp_db_path("optimize-concurrent");
        let path_str = path.to_str().unwrap();
        let db0 = RusqliteBackend::open_library(path_str).unwrap();
        insert_snapshot_item(&db0, "PAPER001", "Original Title", "10.1000/paper.1");
        let db1 = RusqliteBackend::open_library(path_str).unwrap();
        let _ = db1.query_rows("SELECT count(*) AS n FROM items", &[]).unwrap();
        {
            let db2 = RusqliteBackend::open_library(path_str).unwrap();
            let _ = db2
                .query_rows("SELECT * FROM items WHERE key = 'PAPER001'", &[])
                .unwrap();
            db2.execute_batch("PRAGMA optimize(0x10002);").unwrap();
        }
        db1.execute(
            "UPDATE items SET title = ?, data = json_set(data, '$.title', ?) WHERE key = ?",
            &[
                SqlValue::Text("Edited Title".to_owned()),
                SqlValue::Text("Edited Title".to_owned()),
                SqlValue::Text("PAPER001".to_owned()),
            ],
        )
        .unwrap();
        drop(db1);
        drop(db0);
        remove_db_files(&path);
    }

    #[test]
    fn proof_swar_4_digits_and_zn_iso_date_sql_glob_equivalence() {
        // Exhaustive boundary & carry-interaction proof over all 4 byte positions (9^4 = 6,561 cases).
        const BOUNDARY_BYTES: [u8; 9] = [0x00, 0x2F, 0x30, 0x35, 0x39, 0x3A, 0x7F, 0x80, 0xFF];
        for &b0 in &BOUNDARY_BYTES {
            for &b1 in &BOUNDARY_BYTES {
                for &b2 in &BOUNDARY_BYTES {
                    for &b3 in &BOUNDARY_BYTES {
                        let bytes = [b0, b1, b2, b3];
                        let expected = bytes.iter().all(u8::is_ascii_digit);
                        assert_eq!(
                            is_4_ascii_digits_swar(&bytes),
                            expected,
                            "SWAR mismatch for {bytes:02x?}"
                        );
                    }
                }
            }
        }
        // Exhaustive single-lane sweep across all 256 byte values in each of the 4 positions.
        for pos in 0..4 {
            for byte in 0u8..=255 {
                let mut bytes = *b"2024";
                bytes[pos] = byte;
                assert_eq!(
                    is_4_ascii_digits_swar(&bytes),
                    byte.is_ascii_digit(),
                    "SWAR mismatch at pos={pos}, byte=0x{byte:02x}"
                );
            }
        }

        let db = RusqliteBackend::open_in_memory().unwrap();
        let adversarial_raws: &[Option<&str>] = &[
            None,
            Some(""),
            Some(" "),
            Some("2"),
            Some("20"),
            Some("202"),
            Some("2024"),
            Some("0000"),
            Some("9999"),
            Some("1999"),
            Some("20240"),
            Some("2024 "),
            Some(" 2024"),
            Some(" 2024-05-17"),
            Some("-2024"),
            Some("+2024"),
            Some("-2024-05-17"),
            Some("2024-05"),
            Some("2024-05-"),
            Some("2024-05-1"),
            Some("2024-05-1a"),
            Some("2024-05-ab"),
            Some("2024-05 extra"),
            Some("2024-05/01"),
            Some("2024-05T00:00"),
            Some("0000-00"),
            Some("9999-99"),
            Some("2024-05-17"),
            Some("2024-05-17T12:00:00Z"),
            Some("2024-05-17 extra"),
            Some("1999-12-31 extra"),
            Some("0000-00-00"),
            Some("9999-99-99"),
            Some("2024-05-17\nnext"),
            Some("2024-05-17 東京"),
            Some("2024-5-1"),
            Some("2024-5-01"),
            Some("2024-5"),
            Some("2024/05/17"),
            Some("2024.05.17"),
            Some("/024-05-17"),
            Some(":024-05-17"),
            Some("202/-05-17"),
            Some("202:-05-17"),
            Some("2024-/5-17"),
            Some("2024-:5-17"),
            Some("2024-05-/7"),
            Some("2024-05-:7"),
            Some("abcd-ef-gh"),
            Some("March 2022"),
            Some("1 May 2020"),
            Some("someday"),
            Some("Café"),
            Some("東京"),
            Some("العربية"),
            Some("🧪2024-05-17"),
            Some("2024-05-🧪"),
            Some("[0-9][0-9][0-9][0-9]"),
        ];
        let fallback_years: &[SqlValue] = &[
            SqlValue::Null,
            SqlValue::Integer(2020),
            SqlValue::Integer(-44),
            SqlValue::Integer(0),
            SqlValue::Text("2021".to_owned()),
        ];

        const SQL_NOFB: &str = "SELECT \
            zn_iso_date(?1) AS fast, \
            CASE \
              WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*' THEN substr(?1, 1, 10) \
              WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]*' THEN substr(?1, 1, 7) \
              ELSE CASE WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]' THEN ?1 END \
            END AS legacy";
        const SQL_FB: &str = "SELECT \
            zn_iso_date_fb(?1, ?2) AS fast, \
            CASE \
              WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*' THEN substr(?1, 1, 10) \
              WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]*' THEN substr(?1, 1, 7) \
              ELSE CAST(?2 AS TEXT) \
            END AS legacy";

        for raw in adversarial_raws {
            let raw_val = match raw {
                Some(s) => SqlValue::Text((*s).to_owned()),
                None => SqlValue::Null,
            };
            let rows = db.query_rows(SQL_NOFB, &[raw_val.clone()]).unwrap();
            assert_eq!(
                rows[0].get("fast"),
                rows[0].get("legacy"),
                "zn_iso_date mismatch for raw={raw:?}"
            );
            for yr in fallback_years {
                let rows = db.query_rows(SQL_FB, &[raw_val.clone(), yr.clone()]).unwrap();
                assert_eq!(
                    rows[0].get("fast"),
                    rows[0].get("legacy"),
                    "zn_iso_date_fb mismatch for raw={raw:?}, yr={yr:?}"
                );
            }
        }

        // Numeric `raw` values: SQLite converts numbers to text before GLOB/substr.
        for num_val in [
            SqlValue::Integer(2024),
            SqlValue::Integer(999),
            SqlValue::Integer(-2024),
            SqlValue::Real(2024.5),
        ] {
            let rows = db
                .query_rows(
                    "SELECT zn_iso_date(?1) AS fast, \
                     CAST(CASE \
                       WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*' THEN substr(?1, 1, 10) \
                       WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]*' THEN substr(?1, 1, 7) \
                       ELSE CASE WHEN ?1 GLOB '[0-9][0-9][0-9][0-9]' THEN ?1 END \
                     END AS TEXT) AS legacy",
                    &[num_val.clone()],
                )
                .unwrap();
            assert_eq!(
                rows[0].get("fast"),
                rows[0].get("legacy"),
                "zn_iso_date numeric mismatch for raw={num_val:?}"
            );
            let rows_fb = db
                .query_rows(SQL_FB, &[num_val.clone(), SqlValue::Integer(1984)])
                .unwrap();
            assert_eq!(
                rows_fb[0].get("fast"),
                rows_fb[0].get("legacy"),
                "zn_iso_date_fb numeric mismatch for raw={num_val:?}"
            );
        }
    }

    #[test]
    fn proof_zn_icontains_simd_ascii_casefold_and_utf8_isolation() {
        let check_backend = |db: &RusqliteBackend, label: &str| {
            let eval = |hay: SqlValue, needle: SqlValue| -> Option<i64> {
                let rows = db
                    .query_rows("SELECT zn_icontains(?1, ?2) AS hit", &[hay, needle])
                    .unwrap();
                rows[0].get_i64("hit")
            };

            // NULL propagation
            assert_eq!(eval(SqlValue::Null, SqlValue::Text("a".to_owned())), None, "{label}");
            assert_eq!(eval(SqlValue::Text("a".to_owned()), SqlValue::Null), None, "{label}");
            assert_eq!(eval(SqlValue::Null, SqlValue::Null), None, "{label}");

            // Empty, 1-char, 2-char, 32-char, and 64-char needles
            let n32 = "abcdefghijklmnopqrstuvwxyz012345";
            let n64 = "abcdefghijklmnopqrstuvwxyz012345abcdefghijklmnopqrstuvwxyz012345";
            let hay_long = format!(
                "{{\"title\":\"prefix {} suffix\"}}",
                n64.to_ascii_uppercase()
            );
            let hay_short = "short";
            let cases: [(&str, &str, i64); 33] = [
                ("", "", 1),
                ("abc", "", 1),
                ("", "a", 0),
                ("XYZAbc", "a", 1),
                ("abcdef", "z", 0),
                ("x5y", "5", 1),
                ("{\"tags\":[{\"tag\":\"ML\"}]}", "ml", 1),
                ("Journal of Medical AI", "ai", 1),
                ("Journal of Medicine", "ai", 0),
                (&hay_long, n32, 1),
                (&hay_long, n64, 1),
                (&hay_long, "abcdefghijklmnopqrstuvwxyz012346", 0),
                (&hay_long, "xbcdefghijklmnopqrstuvwxyz012345", 0),
                (hay_short, n32, 0),
                (hay_short, n64, 0),
                // SQLite LIKE wildcard characters `%`, `_`, `\` are literal bytes in zn_icontains
                ("abc", "%", 0),
                ("100% pass", "%", 1),
                ("100% pass", "100%", 1),
                ("axb", "_", 0),
                ("a_b", "_", 1),
                ("a_b", "a_b", 1),
                ("a\\b", "\\", 1),
                ("ab", "\\", 0),
                // Embedded NUL bytes
                ("alpha\0BETA", "beta", 1),
                ("alpha\0BETA", "alpha\0beta", 1),
                ("alpha\0BETA", "\0", 1),
                ("alpha\0BETA", "gamma", 0),
                // Multi-byte UTF-8 surrounding ASCII tokens
                ("東京MLالعربية", "ml", 1),
                ("Café🧪AI", "ai", 1),
                ("Café🧪", "café", 1),
                ("CAFÉ🧪", "café", 0),
                ("東京العربية🧪", "東京", 1),
                ("東京العربية🧪", "🧪", 1),
            ];
            for (hay, needle, expected) in cases {
                assert_eq!(
                    eval(SqlValue::Text(hay.to_owned()), SqlValue::Text(needle.to_owned())),
                    Some(expected),
                    "{label}: hay={hay:?}, needle={needle:?}"
                );
            }

            // TC3a UTF-8 byte isolation: no ASCII byte 0x01..=0x7F matches inside pure multi-byte UTF-8.
            let pure_multibyte = "é東京العربية🧪";
            for b in 1u8..=0x7F {
                let s = String::from(b as char);
                assert_eq!(
                    eval(
                        SqlValue::Text(pure_multibyte.to_owned()),
                        SqlValue::Text(s.clone()),
                    ),
                    Some(0),
                    "{label}: ASCII byte 0x{b:02x} falsely matched multi-byte UTF-8"
                );
            }
        };

        let mem = RusqliteBackend::open_in_memory().unwrap();
        check_backend(&mem, "open_in_memory");

        let path = temp_db_path("zn-funcs-ro");
        let path_str = path.to_str().unwrap();
        {
            let rw = RusqliteBackend::open_file(path_str).unwrap();
            rw.execute_batch("CREATE TABLE t (x TEXT); INSERT INTO t VALUES ('ok');")
                .unwrap();
        }
        {
            let ro = RusqliteBackend::open_readonly(path_str).unwrap();
            check_backend(&ro, "open_readonly");
            // Also verify zn_iso_date & zn_iso_date_fb are registered on open_readonly.
            let d = ro
                .query_rows(
                    "SELECT zn_iso_date('2024-05-17T00:00:00Z') AS a, zn_iso_date_fb('March 2022', 2022) AS b",
                    &[],
                )
                .unwrap();
            assert_eq!(d[0].get_str("a"), Some("2024-05-17"));
            assert_eq!(d[0].get_str("b"), Some("2022"));
        }
        remove_db_files(&path);
    }
}
