#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use rusqlite::{
    Connection, OpenFlags, ToSql, params_from_iter,
    types::{ToSqlOutput, ValueRef},
};

#[cfg(not(target_arch = "wasm32"))]
use zn_base::error::{CoreError, CoreResult};
#[cfg(not(target_arch = "wasm32"))]
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};

#[cfg(not(target_arch = "wasm32"))]
pub struct RusqliteBackend {
    conn: RefCell<Connection>,
    path: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl RusqliteBackend {
    pub fn open_file(path: &str) -> CoreResult<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
        .map_err(|e| CoreError::Sql(e.to_string()))?;
        Ok(Self {
            conn: RefCell::new(conn),
            path: path.to_owned(),
        })
    }

    pub fn open_readonly(path: &str) -> CoreResult<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| CoreError::Sql(e.to_string()))?;
        Ok(Self {
            conn: RefCell::new(conn),
            path: path.to_owned(),
        })
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory().map_err(|e| CoreError::Sql(e.to_string()))?;
        Ok(Self {
            conn: RefCell::new(conn),
            path: ":memory:".to_owned(),
        })
    }

    /// Opens and migrates a Zinc library database, applying the standard runtime PRAGMAs (`openDb` parity).
    pub fn open_library(path: &str) -> CoreResult<Self> {
        let db = if path == ":memory:" {
            Self::open_in_memory()?
        } else {
            Self::open_file(path)?
        };
        db.execute_batch("PRAGMA busy_timeout = 10000;")?;
        crate::migrations::migrate(&db, path, crate::migrations::MigrateOptions::default())?;
        db.execute_batch(
            "PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON; PRAGMA cache_size = -65536; PRAGMA temp_store = MEMORY; PRAGMA mmap_size = 268435456;",
        )?;
        Ok(db)
    }

    /// Opens an already-migrated Zinc library database without re-running migrations or WAL mode switches.
    pub fn open_existing(path: &str) -> CoreResult<Self> {
        let db = if path == ":memory:" {
            Self::open_in_memory()?
        } else {
            Self::open_file(path)?
        };
        db.execute_batch(
            "PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON; PRAGMA cache_size = -65536; PRAGMA temp_store = MEMORY; PRAGMA mmap_size = 268435456;",
        )?;
        Ok(db)
    }

    /// Exports a compact, self-contained SQLite 3 image containing all user metadata tables
    /// (`libraries`, `collections`, `items`, `collection_items`, `item_tags`, `attachments`,
    /// `annotations`, `saved_searches`, `bbt_keys`, `tag_colors`, `view_state`) without the large
    /// `change_log`, `fulltext`, or `sync_base` history tables.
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
        ];

        let dest = Self::open_library(":memory:")?;
        dest.execute_batch("PRAGMA foreign_keys = OFF;")?;

        // Drop all triggers before bulk copy so inserting 100k+ tags/items does not fire
        // per-row FTS5/change_log triggers; we rebuild the FTS indexes once and restore triggers.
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

        // Read existing tables on both sides so schema drift never causes failures.
        let table_columns = |backend: &dyn SqlBackend, table: &str| -> CoreResult<Vec<String>> {
            let rows = backend.query_rows(&format!("PRAGMA table_info(\"{table}\")"), &[])?;
            Ok(rows
                .into_iter()
                .filter_map(|r| r.get_str("name").map(str::to_owned))
                .collect())
        };

        dest.execute_batch("BEGIN IMMEDIATE;")?;
        let copy_res = (|| -> CoreResult<()> {
            for &table in METADATA_TABLES {
                let src_cols = table_columns(source, table)?;
                if src_cols.is_empty() {
                    continue;
                }
                let dst_cols = table_columns(&dest, table)?;
                if dst_cols.is_empty() {
                    continue;
                }
                let shared: Vec<String> = src_cols
                    .into_iter()
                    .filter(|c| dst_cols.contains(c))
                    .collect();
                if shared.is_empty() {
                    continue;
                }

                // Clear any default seed row (e.g. libraries id=1) before copying exact source rows.
                dest.execute(&format!("DELETE FROM \"{table}\""), &[])?;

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
                    continue;
                }

                let conn = dest.conn.borrow();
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
            }

            // Drop the large all-fields trigram table (`quick_all`, ~54 MiB on 7k items) from the
            // transient browser snapshot: `zn-db` checks `has_quick_all()` at query time and falls
            // back cleanly to `LIKE`, while `quick_search` and `tag_trigram` stay fast and compact.
            dest.execute("DROP TABLE IF EXISTS quick_all", &[])?;
            crate::migrations::rebuild_quick_index(&dest)?;
            crate::migrations::rebuild_tag_trigram(&dest)?;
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

    pub fn path(&self) -> &str {
        &self.path
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct SqlValueRef<'a>(&'a SqlValue);

#[cfg(not(target_arch = "wasm32"))]
impl ToSql for SqlValueRef<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        let vr = match self.0 {
            SqlValue::Null => ValueRef::Null,
            SqlValue::Integer(i) => ValueRef::Integer(*i),
            SqlValue::Real(f) => ValueRef::Real(*f),
            SqlValue::Text(s) => ValueRef::Text(s.as_bytes()),
            SqlValue::Blob(b) => ValueRef::Blob(b.as_slice()),
        };
        Ok(ToSqlOutput::Borrowed(vr))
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
}
