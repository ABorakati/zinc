use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::CoreResult;

/// Parameter / column value passed across the `SqlBackend` boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SqlValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Real(f) => Some(*f),
            Self::Integer(i) => Some(*i as f64),
            _ => None,
        }
    }

    pub fn as_blob(&self) -> Option<&[u8]> {
        match self {
            Self::Blob(b) => Some(b.as_slice()),
            _ => None,
        }
    }
}

/// Ordered column-name / value pairs returned by `SqlBackend::query_rows`.
///
/// Column names are shared across all rows of a result set via `Arc<[String]>`
/// so each row allocates only its `Vec<SqlValue>` without cloning column names.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SqlRow {
    names: Arc<[String]>,
    values: Vec<SqlValue>,
}

impl SqlRow {
    pub fn new(names: Arc<[String]>, values: Vec<SqlValue>) -> Self {
        debug_assert_eq!(names.len(), values.len());
        Self { names, values }
    }

    pub fn from_pairs(cols: Vec<(String, SqlValue)>) -> Self {
        let mut names = Vec::with_capacity(cols.len());
        let mut values = Vec::with_capacity(cols.len());
        for (name, value) in cols {
            names.push(name);
            values.push(value);
        }
        Self {
            names: Arc::from(names),
            values,
        }
    }

    #[inline]
    pub fn get(&self, name: &str) -> Option<&SqlValue> {
        let idx = self.names.iter().position(|k| k == name)?;
        self.values.get(idx)
    }

    #[inline]
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(SqlValue::as_str)
    }

    #[inline]
    pub fn get_i64(&self, name: &str) -> Option<i64> {
        self.get(name).and_then(SqlValue::as_i64)
    }

    #[inline]
    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.get(name).and_then(SqlValue::as_f64)
    }

    #[inline]
    pub fn get_blob(&self, name: &str) -> Option<&[u8]> {
        self.get(name).and_then(SqlValue::as_blob)
    }

    #[inline]
    pub fn at(&self, index: usize) -> Option<&SqlValue> {
        self.values.get(index)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.values.len().min(self.names.len())
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &SqlValue)> {
        self.names
            .iter()
            .zip(self.values.iter())
            .map(|(k, v)| (k.as_str(), v))
    }

    #[inline]
    pub fn names(&self) -> &[String] {
        &self.names
    }

    #[inline]
    pub fn values(&self) -> &[SqlValue] {
        &self.values
    }
}

impl Serialize for SqlRow {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeSeq, SerializeStruct};

        struct ColsSeq<'a>(&'a SqlRow);

        impl Serialize for ColsSeq<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
                for (name, val) in self.0.iter() {
                    seq.serialize_element(&(name, val))?;
                }
                seq.end()
            }
        }

        let mut state = serializer.serialize_struct("SqlRow", 1)?;
        state.serialize_field("cols", &ColsSeq(self))?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for SqlRow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct SqlRowWire {
            cols: Vec<(String, SqlValue)>,
        }
        let wire = SqlRowWire::deserialize(deserializer)?;
        Ok(Self::from_pairs(wire.cols))
    }
}

/// Portable SQLite backend implemented by `RusqliteBackend` (native) and `WasmSqlBackend` (browser).
pub trait SqlBackend {
    fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>>;
    fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize>;
    fn execute_batch(&self, sql: &str) -> CoreResult<()>;
    fn last_insert_rowid(&self) -> CoreResult<i64>;

    fn begin_transaction(&self) -> CoreResult<()> {
        self.execute_batch("BEGIN IMMEDIATE")
    }

    /// Ends the transaction either way: SQLite leaves it open when a commit fails, for example on a
    /// full disk, and then nothing could be written through this connection any more.
    fn commit(&self) -> CoreResult<()> {
        self.execute_batch("COMMIT").inspect_err(|_| {
            let _ = self.rollback();
        })
    }

    fn rollback(&self) -> CoreResult<()> {
        self.execute_batch("ROLLBACK")
    }
}

/// Portable filesystem abstraction for native disk storage and browser OPFS / virtual FS.
pub trait FsBackend {
    fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>>;
    fn read_to_string(&self, path: &str) -> CoreResult<String> {
        let bytes = self.read_bytes(path)?;
        String::from_utf8(bytes).map_err(|e| crate::error::CoreError::Io(e.to_string()))
    }
    fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()>;
    fn exists(&self, path: &str) -> bool;
    fn remove_file(&self, path: &str) -> CoreResult<()>;
    fn create_dir_all(&self, path: &str) -> CoreResult<()>;
    fn read_dir(&self, path: &str) -> CoreResult<Vec<String>>;
    fn file_size(&self, path: &str) -> CoreResult<u64>;
    /// Copies `from` to `to`, checking that the copy matches the original.
    /// Returns `None` if this backend does not implement a direct copy.
    fn copy_file_verified(&self, _from: &str, _to: &str) -> Option<CoreResult<()>> {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<Vec<u8>>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Vec<u8>,
}

/// Portable outbound HTTP abstraction (native client vs. browser `fetch`).
pub trait HttpBackend {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse>;

    /// Sends requests that do not depend on each other and returns the answers in the same order.
    /// A backend that can send several at once overrides this.
    fn send_all(&self, reqs: Vec<HttpRequest>) -> Vec<CoreResult<HttpResponse>> {
        reqs.into_iter().map(|req| self.send(req)).collect()
    }
}

/// Portable wall-clock abstraction so timestamps stay deterministic in tests and work on wasm32.
pub trait Clock {
    fn now_ms(&self) -> i64;
    fn now_iso(&self) -> String;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_row_accessors_and_serde_roundtrip() {
        let names: Arc<[String]> = Arc::from(["id".to_owned(), "title".to_owned(), "score".to_owned(), "raw".to_owned()]);
        let row = SqlRow::new(
            Arc::clone(&names),
            vec![
                SqlValue::Integer(42),
                SqlValue::Text("hello".to_owned()),
                SqlValue::Real(3.5),
                SqlValue::Blob(vec![1, 2, 3]),
            ],
        );

        assert_eq!(row.len(), 4);
        assert!(!row.is_empty());
        assert_eq!(row.get_i64("id"), Some(42));
        assert_eq!(row.get_str("title"), Some("hello"));
        assert_eq!(row.get_f64("score"), Some(3.5));
        assert_eq!(row.get_blob("raw"), Some(&[1u8, 2, 3][..]));
        assert_eq!(row.at(0), Some(&SqlValue::Integer(42)));
        assert_eq!(row.at(4), None);
        assert_eq!(row.get("missing"), None);

        let pairs: Vec<(&str, &SqlValue)> = row.iter().collect();
        assert_eq!(pairs.len(), 4);
        assert_eq!(pairs[1], ("title", &SqlValue::Text("hello".to_owned())));

        let json = serde_json::to_string(&row).unwrap();
        assert_eq!(
            json,
            r#"{"cols":[["id",42],["title","hello"],["score",3.5],["raw",[1,2,3]]]}"#
        );
        let decoded: SqlRow = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, row);

        let empty = SqlRow::default();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
    }
}
