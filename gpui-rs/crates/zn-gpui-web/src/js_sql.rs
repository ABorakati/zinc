//! `SqlBackend` implementation bridged to `@sqlite.org/sqlite-wasm` callbacks on `globalThis`.

use std::sync::Arc;

use serde_json::Value;
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};

#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_sql_query(handle: u32, sql: &str, params_json: &str) -> Result<String, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_sql_exec(handle: u32, sql: &str, params_json: &str) -> Result<i32, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_sql_exec_batch(handle: u32, sql: &str) -> Result<String, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_sql_last_rowid(handle: u32) -> Result<i64, JsValue>;
}

#[cfg(target_arch = "wasm32")]
fn js_err_string(v: JsValue) -> String {
    if let Some(s) = v.as_string() {
        return s;
    }
    if v.is_object() {
        if let Ok(msg) = js_sys::Reflect::get(&v, &JsValue::from_str("message")) {
            if let Some(s) = msg.as_string() {
                return s;
            }
        }
    }
    if let Some(n) = v.as_f64() {
        return n.to_string();
    }
    if let Some(b) = v.as_bool() {
        return b.to_string();
    }
    if v.is_null() {
        return "null".to_owned();
    }
    if v.is_undefined() {
        return "undefined".to_owned();
    }
    format!("{v:?}")
}

/// Encode `SqlValue` parameters as JSON matching `zn_base::traits::SqlValue` serde format.
pub fn encode_params_json(params: &[SqlValue]) -> CoreResult<String> {
    serde_json::to_string(params).map_err(|e| CoreError::Json(e.to_string()))
}

fn json_to_sql_value(val: Value) -> CoreResult<SqlValue> {
    match val {
        Value::Null => Ok(SqlValue::Null),
        Value::Bool(b) => Ok(SqlValue::Integer(if b { 1 } else { 0 })),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(SqlValue::Integer(i))
            } else if let Some(u) = n.as_u64() {
                Ok(i64::try_from(u)
                    .map(SqlValue::Integer)
                    .unwrap_or_else(|_| SqlValue::Real(u as f64)))
            } else if let Some(f) = n.as_f64() {
                Ok(SqlValue::Real(f))
            } else {
                Err(CoreError::Sql("invalid numeric value in SQL row".to_owned()))
            }
        }
        Value::String(s) => Ok(SqlValue::Text(s)),
        Value::Array(arr) => {
            let mut bytes = Vec::with_capacity(arr.len());
            for item in arr {
                let b = item
                    .as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(|| CoreError::Sql("invalid byte in SQL blob array".to_owned()))?;
                bytes.push(b);
            }
            Ok(SqlValue::Blob(bytes))
        }
        Value::Object(mut obj) => {
            let blob_arr = obj
                .remove("__blob__")
                .or_else(|| obj.remove("data"))
                .and_then(|v| match v {
                    Value::Array(a) => Some(a),
                    _ => None,
                });
            if let Some(arr) = blob_arr {
                return json_to_sql_value(Value::Array(arr));
            }
            Err(CoreError::Sql("unsupported object value in SQL row".to_owned()))
        }
    }
}

fn decode_row_object(mut obj: serde_json::Map<String, Value>) -> CoreResult<SqlRow> {
    let is_wrapped = obj.len() == 1
        && obj.get("cols").is_some_and(|v| {
            matches!(
                v,
                Value::Array(entries)
                    if entries.iter().all(|e| matches!(
                        e,
                        Value::Array(pair) if pair.len() == 2 && pair[0].is_string()
                    ))
            )
        });
    if is_wrapped {
        if let Some(Value::Array(entries)) = obj.remove("cols") {
            let mut cols = Vec::with_capacity(entries.len());
            for entry in entries {
                let Value::Array(mut pair) = entry else {
                    unreachable!();
                };
                let val = pair.pop().unwrap();
                let Value::String(name) = pair.pop().unwrap() else {
                    unreachable!();
                };
                cols.push((name, json_to_sql_value(val)?));
            }
            return Ok(SqlRow::from_pairs(cols));
        }
    }

    let mut cols = Vec::with_capacity(obj.len());
    for (name, val) in obj {
        cols.push((name, json_to_sql_value(val)?));
    }
    Ok(SqlRow::from_pairs(cols))
}

/// Decode the columnar result `{"cols":["a","b"],"rows":[[1,"x"],[2,"y"]]}`: column names appear
/// once per query and are shared by every row.
fn decode_columnar_rows(mut obj: serde_json::Map<String, Value>) -> CoreResult<Vec<SqlRow>> {
    let Some(Value::Array(col_values)) = obj.remove("cols") else {
        return Err(CoreError::Sql(
            "columnar SQL result needs a `cols` array".to_owned(),
        ));
    };
    let mut names = Vec::with_capacity(col_values.len());
    for col in col_values {
        let Value::String(name) = col else {
            return Err(CoreError::Sql(
                "columnar SQL result column names must be strings".to_owned(),
            ));
        };
        names.push(name);
    }
    let names: Arc<[String]> = Arc::from(names);

    let Some(Value::Array(raw_rows)) = obj.remove("rows") else {
        return Err(CoreError::Sql(
            "columnar SQL result needs a `rows` array".to_owned(),
        ));
    };
    let mut rows = Vec::with_capacity(raw_rows.len());
    for raw_row in raw_rows {
        let Value::Array(cells) = raw_row else {
            return Err(CoreError::Sql(
                "columnar SQL row must be a JSON array".to_owned(),
            ));
        };
        if cells.len() != names.len() {
            return Err(CoreError::Sql(format!(
                "columnar SQL row has {} values for {} columns",
                cells.len(),
                names.len()
            )));
        }
        let mut values = Vec::with_capacity(cells.len());
        for cell in cells {
            values.push(json_to_sql_value(cell)?);
        }
        rows.push(SqlRow::new(Arc::clone(&names), values));
    }
    Ok(rows)
}

/// Decode JSON returned by `globalThis.js_sql_query` into `Vec<SqlRow>`.
///
/// Accepts the columnar object `{"cols":[...],"rows":[[...],...]}` and, for older callers
/// (the extension db-worker), an array of row objects (`{"cols":[[name,value],...]}` or plain maps).
pub fn decode_rows_json(raw: &str) -> CoreResult<Vec<SqlRow>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|e| CoreError::Sql(e.to_string()))?;
    match val {
        Value::Object(obj) => {
            if let Some(err) = obj.get("error").and_then(Value::as_str) {
                return Err(CoreError::Sql(err.to_owned()));
            }
            if obj.contains_key("cols") && obj.contains_key("rows") {
                return decode_columnar_rows(obj);
            }
            Err(CoreError::Sql(
                "js_sql_query must return a columnar result or a JSON array of rows".to_owned(),
            ))
        }
        Value::Array(arr) => {
            let mut rows = Vec::with_capacity(arr.len());
            for item in arr {
                let Value::Object(obj) = item else {
                    return Err(CoreError::Sql("SQL row must be a JSON object".to_owned()));
                };
                rows.push(decode_row_object(obj)?);
            }
            Ok(rows)
        }
        _ => Err(CoreError::Sql(
            "js_sql_query must return a JSON array of rows".to_owned(),
        )),
    }
}

/// Parse JSON or empty status string returned by `globalThis.js_sql_exec_batch`.
pub fn parse_exec_batch_result(raw: &str) -> CoreResult<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.starts_with('{') {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
            if let Some(err) = obj.get("error").and_then(Value::as_str) {
                return Err(CoreError::Sql(err.to_owned()));
            }
            if obj.get("ok").and_then(Value::as_bool) == Some(true) {
                return Ok(());
            }
        }
    }
    Err(CoreError::Sql(trimmed.to_owned()))
}

/// `SqlBackend` bridged to JS SQLite callbacks (`globalThis.js_sql_*`).
pub struct JsSqlBackend {
    handle: u32,
}

impl JsSqlBackend {
    pub fn new(handle: u32) -> Self {
        Self { handle }
    }

    pub fn handle(&self) -> u32 {
        self.handle
    }
}

#[cfg(target_arch = "wasm32")]
impl SqlBackend for JsSqlBackend {
    fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        let params_json = encode_params_json(params)?;
        let raw = js_sql_query(self.handle, sql, &params_json)
            .map_err(|e| CoreError::Sql(js_err_string(e)))?;
        decode_rows_json(&raw)
    }

    fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
        let params_json = encode_params_json(params)?;
        let changed = js_sql_exec(self.handle, sql, &params_json)
            .map_err(|e| CoreError::Sql(js_err_string(e)))?;
        if changed < 0 {
            return Err(CoreError::Sql(format!(
                "js_sql_exec failed with status {changed}"
            )));
        }
        Ok(changed as usize)
    }

    fn execute_batch(&self, sql: &str) -> CoreResult<()> {
        let res = js_sql_exec_batch(self.handle, sql)
            .map_err(|e| CoreError::Sql(js_err_string(e)))?;
        parse_exec_batch_result(&res)
    }

    fn last_insert_rowid(&self) -> CoreResult<i64> {
        let id = js_sql_last_rowid(self.handle).map_err(|e| CoreError::Sql(js_err_string(e)))?;
        if id < 0 {
            return Err(CoreError::Sql(format!(
                "js_sql_last_rowid failed with status {id}"
            )));
        }
        Ok(id)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl SqlBackend for JsSqlBackend {
    fn query_rows(&self, _sql: &str, _params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        Err(CoreError::Sql(
            "JsSqlBackend is only available on wasm32 targets".to_owned(),
        ))
    }

    fn execute(&self, _sql: &str, _params: &[SqlValue]) -> CoreResult<usize> {
        Err(CoreError::Sql(
            "JsSqlBackend is only available on wasm32 targets".to_owned(),
        ))
    }

    fn execute_batch(&self, _sql: &str) -> CoreResult<()> {
        Err(CoreError::Sql(
            "JsSqlBackend is only available on wasm32 targets".to_owned(),
        ))
    }

    fn last_insert_rowid(&self) -> CoreResult<i64> {
        Err(CoreError::Sql(
            "JsSqlBackend is only available on wasm32 targets".to_owned(),
        ))
    }
}
