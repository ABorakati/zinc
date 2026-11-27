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
}
