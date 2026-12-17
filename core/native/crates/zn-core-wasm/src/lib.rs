use serde_json::Value;
use wasm_bindgen::prelude::*;
use zn_core::error::{CoreError, CoreResult};
use zn_core::traits::{SqlBackend, SqlRow, SqlValue};

mod browser_library;

// ---- JS SqlBackend bridge (no js-sys required) -------------------------------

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

fn js_err_string(v: JsValue) -> String {
    if let Some(s) = v.as_string() {
        return s;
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

fn to_js_error(err: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&err.to_string())
}

pub(crate) fn encode_params_json(params: &[SqlValue]) -> CoreResult<String> {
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
                    if entries
                        .iter()
                        .all(|e| matches!(e, Value::Array(pair) if pair.len() == 2 && pair[0].is_string()))
            )
        });
    if is_wrapped && let Some(Value::Array(entries)) = obj.remove("cols") {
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

    let mut cols = Vec::with_capacity(obj.len());
    for (name, val) in obj {
        cols.push((name, json_to_sql_value(val)?));
    }
    Ok(SqlRow::from_pairs(cols))
}

pub(crate) fn decode_rows_json(raw: &str) -> CoreResult<Vec<SqlRow>> {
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
            Err(CoreError::Sql(
                "js_sql_query must return a JSON array of rows".to_owned(),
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

pub(crate) fn parse_exec_batch_result(raw: &str) -> CoreResult<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.starts_with('{')
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed)
    {
        if let Some(err) = obj.get("error").and_then(Value::as_str) {
            return Err(CoreError::Sql(err.to_owned()));
        }
        if obj.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(());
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
        let id = js_sql_last_rowid(self.handle)
            .map_err(|e| CoreError::Sql(js_err_string(e)))?;
        if id < 0 {
            return Err(CoreError::Sql(format!(
                "js_sql_last_rowid failed with status {id}"
            )));
        }
        Ok(id)
    }
}

// ---- Schema -----------------------------------------------------------------

#[wasm_bindgen]
pub fn schema_version() -> u32 {
    zn_core::schema::schema_version()
}

#[wasm_bindgen]
pub fn schema_json() -> String {
    serde_json::to_string(zn_core::schema::get_schema()).unwrap_or_else(|_| "{}".to_owned())
}

// ---- Phase 1: IO importers, exporters, detection ----------------------------

#[wasm_bindgen]
pub fn parse_endnote_xml_json(xml: &str) -> String {
    zn_core::io::endnote::parse_endnote_xml_json(xml)
}

#[wasm_bindgen]
pub fn parse_mods_json(xml: &str) -> String {
    zn_core::io::mods::parse_mods_json(xml)
}

#[wasm_bindgen]
pub fn parse_nbib_json(text: &str) -> String {
    zn_core::io::pubmed::parse_nbib_json(text)
}

#[wasm_bindgen]
pub fn parse_ris_json(text: &str) -> String {
    zn_core::io::ris::parse_ris_json(text)
}

#[wasm_bindgen]
pub fn parse_zotero_rdf_json(xml: &str) -> String {
    zn_core::io::rdf::parse_zotero_rdf_json(xml)
}

#[wasm_bindgen]
pub fn parse_bibtex_json(text: &str) -> String {
    zn_core::io::bibtex::parse_bibtex_json(text)
}

#[wasm_bindgen]
pub fn parse_csl_json(text: &str) -> String {
    zn_core::io::csljson::parse_csl_json(text)
}

#[wasm_bindgen]
pub fn detect_format(text: &str) -> Option<String> {
    zn_core::io::detect::detect_format(text).map(str::to_owned)
}

#[wasm_bindgen]
pub fn to_latex(input: &str) -> String {
    zn_core::io::export::to_latex(input)
}

#[wasm_bindgen]
pub fn export_items_json(
    format: &str,
    items_json: &str,
    opts_json: Option<String>,
) -> Result<String, JsValue> {
    zn_core::io::export::export_items_json(format, items_json, opts_json.as_deref())
        .map_err(to_js_error)
}

// ---- Phase 1: Better BibTeX -------------------------------------------------

#[wasm_bindgen]
pub fn bbt_parse_formula_json(source: &str) -> String {
    zn_core::bbt::formula::parse_formula_json(source)
}

#[wasm_bindgen]
pub fn bbt_evaluate_formula_json(source: &str, item_json: &str, settings_json: &str) -> String {
    zn_core::bbt::formula::evaluate_formula_json(source, item_json, settings_json)
}

#[wasm_bindgen]
pub fn bbt_generate_citekey_json(item_json: &str, settings_json: &str) -> String {
    zn_core::bbt::formula::generate_citekey_json(item_json, settings_json)
}

#[wasm_bindgen]
pub fn bbt_export_json(format: &str, items_json: &str, settings_json: &str) -> String {
    zn_core::bbt::export_bibtex::export_bbt_json(format, items_json, settings_json)
}

// ---- Phase 1: References, identifiers, venue, dates, version ----------------

#[wasm_bindgen]
pub fn parse_bibliography_json(text: &str) -> String {
    zn_core::references::parse::parse_bibliography_json(text)
}

#[wasm_bindgen]
pub fn parse_identifiers_json(text: &str) -> String {
    zn_core::additems::identifiers::parse_identifiers_json(text)
}

#[wasm_bindgen]
pub fn venue_of_json(data_json: &str, item_type: Option<String>) -> String {
    zn_core::util::venue::venue_of_json(data_json, item_type.as_deref())
}

#[wasm_bindgen]
pub fn preprint_server_json(data_json: &str) -> String {
    zn_core::util::venue::preprint_server_json(data_json)
}

#[wasm_bindgen]
pub fn zotero_str_to_multipart(input: &str, current_year: i32) -> String {
    zn_core::zotero_db::date::str_to_multipart(input, current_year)
}

#[wasm_bindgen]
pub fn compare_versions(a: &str, b: &str) -> Result<i32, JsValue> {
    zn_core::util::version::compare_versions(a, b).map_err(to_js_error)
}

// ---- Phase 1: Pure-Rust hayro PDF & HTML text extraction --------------------

#[wasm_bindgen]
pub fn extract_pdf_text_json(
    bytes: &[u8],
    max_pages: Option<u32>,
    max_chars: Option<u32>,
) -> Result<String, JsValue> {
    zn_core::extract::pdf_hayro::extract_pdf_text_json(
        bytes,
        max_pages.map(|n| n as usize),
        max_chars.map(|n| n as usize),
    )
    .map_err(to_js_error)
}

#[wasm_bindgen]
pub fn extract_html_text_json(html: &str, max_chars: Option<u32>) -> String {
    zn_core::extract::html::extract_html_text_json(html, max_chars.map(|n| n as usize))
}

// ---- Phase 1: Pure-Rust PDF annotations (zn-pdf-annot) ----------------------

#[wasm_bindgen]
pub fn read_pdf_annotations_json(pdf_bytes: &[u8]) -> Result<String, JsValue> {
    zn_core::pdf_annot::read_pdf_annotations_json(pdf_bytes).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn write_pdf_annotations_json(
    pdf_bytes: &[u8],
    annotations_json: &str,
) -> Result<Vec<u8>, JsValue> {
    zn_core::pdf_annot::write_pdf_annotations_json(pdf_bytes, annotations_json).map_err(to_js_error)
}

// ---- Phase 1: Pure-Rust Notes HTML <-> Markdown (zn-notes) ------------------

#[wasm_bindgen]
pub fn html_to_markdown(html: &str) -> String {
    zn_core::notes::html_to_markdown(html)
}

#[wasm_bindgen]
pub fn markdown_to_html(md: &str) -> String {
    zn_core::notes::markdown_to_html(md)
}

#[wasm_bindgen]
pub fn batch_html_to_markdown_json(htmls_json: &str) -> Result<String, JsValue> {
    zn_core::notes::batch_html_to_markdown_json(htmls_json).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn note_plain_text_and_title_json(html: &str) -> Result<String, JsValue> {
    let (text, title) = zn_core::notes::note_plain_text_and_title(html);
    serde_json::to_string(&serde_json::json!({ "text": text, "title": title }))
        .map_err(to_js_error)
}

// ---- Phase 1: Pure-Rust Hayagriva CSL Citation Engine (zn-cite) -------------

#[wasm_bindgen]
pub fn hayagriva_format_json(req_json: &str) -> Result<String, JsValue> {
    zn_core::cite::hayagriva_format_json(req_json).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn hayagriva_preview_json(req_json: &str) -> Result<String, JsValue> {
    zn_core::cite::hayagriva_preview_json(req_json).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn hayagriva_format_doc_json(req_json: &str) -> Result<String, JsValue> {
    zn_core::cite::hayagriva_format_doc_json(req_json).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn hayagriva_clear_cache() {
    zn_core::cite::hayagriva_clear_cache();
}

// ---- Phase 2 & 3: Coarse DB / Search / API dispatch over JsSqlBackend -------

#[wasm_bindgen]
pub fn wasm_migrate(db_handle: u32) -> Result<String, JsValue> {
    let db = JsSqlBackend::new(db_handle);
    let res = zn_core::migrations::migrate(
        &db,
        ":memory:",
        zn_core::migrations::MigrateOptions::default(),
    )
    .map_err(to_js_error)?;
    serde_json::to_string(&res).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn wasm_route_api(db_handle: u32, req_json: &str) -> Result<Option<String>, JsValue> {
    let req: zn_core::types::ApiRequest =
        serde_json::from_str(req_json).map_err(to_js_error)?;
    let db = JsSqlBackend::new(db_handle);

    // Browser OPFS attachment upload (`POST /api/add/file`), PDF text/identifier inspection
    // (`POST /api/add/inspect-pdf`), parent creation (`POST /api/add/create-parent`), and file
    // read (`GET /api/attachments/:key/file`) need `JsFsBackend`, which is only in `zn-core-wasm`.
    let method = req.method.to_ascii_uppercase();
    let normalized_path = req.path.trim_end_matches('/');
    if method == "POST"
        && matches!(
            normalized_path,
            "/api/add/file" | "/api/add/inspect-pdf" | "/api/add/create-parent"
        )
    {
        let env = zn_core::additems::api::AddFileEnv {
            db_file: Some(browser_library::LIBRARY_PATH.to_owned()),
            own_storage_dir: Some(browser_library::STORAGE_ROOT.to_owned()),
            ..Default::default()
        };
        if let Some(res) = zn_core::additems::api::handle_add_items_api(
            &db,
            &zn_core::connector::handlers::DisabledHttpBackend,
            &JsFsBackend,
            &req,
            &env,
            &zn_core::references::sources::NetOptions::default(),
            None,
        ) {
            return serde_json::to_string(&res).map(Some).map_err(to_js_error);
        }
    }
    if (method == "GET" || method == "HEAD")
        && let Some(rest) = req.path.strip_prefix("/api/attachments/")
        && let Some(key) = rest.strip_suffix("/file")
        && !key.is_empty()
        && !key.contains('/')
    {
        let res = match zn_core::db::attachments::get_attachment(&db, key) {
            Ok(Some(att)) => match att.path.as_deref().filter(|p| !p.trim().is_empty()) {
                Some(path) => match zn_core::traits::FsBackend::read_bytes(&JsFsBackend, path) {
                    Ok(bytes) => {
                        let mut headers = std::collections::BTreeMap::new();
                        headers.insert(
                            "content-type".to_owned(),
                            att.content_type
                                .unwrap_or_else(|| "application/octet-stream".to_owned()),
                        );
                        headers.insert("cache-control".to_owned(), "no-store".to_owned());
                        zn_core::types::ApiResponse {
                            status: 200,
                            headers,
                            body: if method == "HEAD" { Vec::new() } else { bytes },
                        }
                    }
                    Err(_) => zn_core::http::json_response(
                        404,
                        &serde_json::json!({ "error": "attachment file not found" }),
                    ),
                },
                None => zn_core::http::json_response(
                    404,
                    &serde_json::json!({ "error": "attachment has no stored file" }),
                ),
            },
            Ok(None) => zn_core::http::json_response(
                404,
                &serde_json::json!({ "error": "attachment not found" }),
            ),
            Err(e) => zn_core::http::error_response(&e),
        };
        return serde_json::to_string(&res).map(Some).map_err(to_js_error);
    }

    let Some(res) = zn_core::http::route_core_api(&db, &req) else {
        return Ok(None);
    };
    serde_json::to_string(&res).map(Some).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn wasm_search_items(db_handle: u32, q: &str, opts_json: &str) -> Result<String, JsValue> {
    let opts: zn_core::search::fts::SearchOpts = if opts_json.trim().is_empty() {
        zn_core::search::fts::SearchOpts::default()
    } else {
        serde_json::from_str(opts_json).map_err(to_js_error)?
    };
    let db = JsSqlBackend::new(db_handle);
    let res = zn_core::search::fts::search_items(&db, q, opts).map_err(to_js_error)?;
    serde_json::to_string(&res).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn wasm_index_item(db_handle: u32, key: &str) -> Result<(), JsValue> {
    let db = JsSqlBackend::new(db_handle);
    zn_core::search::fts::index_item(&db, key).map_err(to_js_error)
}

#[wasm_bindgen]
pub fn wasm_rebuild_search_index(db_handle: u32) -> Result<(), JsValue> {
    let db = JsSqlBackend::new(db_handle);
    zn_core::search::fts::rebuild_search_index(&db).map_err(to_js_error)
}

// ---- Browser library: connector saves, import, export, empty (CONTRACT.md) ---

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_sql_open_image(handle: u32, fs_path: &str) -> Result<(), JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_sql_open_memory(handle: u32) -> Result<(), JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_sql_close(handle: u32) -> Result<(), JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_sql_serialize(handle: u32) -> Result<Vec<u8>, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_fs_read(path: &str) -> Result<Vec<u8>, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_fs_write(path: &str, data: &[u8]) -> Result<(), JsValue>;

    #[wasm_bindgen(js_namespace = globalThis)]
    fn js_fs_exists(path: &str) -> bool;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_fs_remove(path: &str) -> Result<(), JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_fs_mkdir(path: &str) -> Result<(), JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_fs_readdir(path: &str) -> Result<String, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, catch)]
    fn js_fs_size(path: &str) -> Result<f64, JsValue>;
}

/// `FsBackend` over the worker's durable file store (`globalThis.js_fs_*`, a SQLite table in OPFS).
/// Paths are looked up case-insensitively and keep the case they were written with; `remove_file` removes a file or a whole folder;
/// `read_dir` fails on a file.
pub struct JsFsBackend;

fn io_err(e: JsValue) -> CoreError {
    CoreError::Io(js_err_string(e))
}

impl zn_core::traits::FsBackend for JsFsBackend {
    fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
        js_fs_read(path).map_err(io_err)
    }

    fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
        js_fs_write(path, data).map_err(io_err)
    }

    fn exists(&self, path: &str) -> bool {
        js_fs_exists(path)
    }

    fn remove_file(&self, path: &str) -> CoreResult<()> {
        js_fs_remove(path).map_err(io_err)
    }

    fn create_dir_all(&self, path: &str) -> CoreResult<()> {
        js_fs_mkdir(path).map_err(io_err)
    }

    fn read_dir(&self, path: &str) -> CoreResult<Vec<String>> {
        let raw = js_fs_readdir(path).map_err(io_err)?;
        serde_json::from_str(&raw).map_err(|e| CoreError::Io(e.to_string()))
    }

    fn file_size(&self, path: &str) -> CoreResult<u64> {
        js_fs_size(path).map(|n| n as u64).map_err(io_err)
    }
}

/// A second SQLite connection of the worker (handle 2 or 3), closed when dropped.
struct JsScratch {
    backend: JsSqlBackend,
}

impl Drop for JsScratch {
    fn drop(&mut self) {
        let _ = js_sql_close(self.backend.handle());
    }
}

impl browser_library::ScratchDb for JsScratch {
    fn sql(&self) -> &dyn SqlBackend {
        &self.backend
    }
}

/// What the import and export ask of the worker: other connections, and the library's bytes.
struct JsDbHost {
    library: u32,
    next: std::cell::Cell<u32>,
}

impl JsDbHost {
    fn new(library: u32) -> Self {
        Self {
            library,
            next: std::cell::Cell::new(library + 1),
        }
    }

    fn alloc(&self) -> u32 {
        let h = self.next.get();
        self.next.set(h + 1);
        h
    }
}

impl browser_library::DbHost for JsDbHost {
    fn open_image(&self, fs_path: &str) -> CoreResult<Box<dyn browser_library::ScratchDb>> {
        let handle = self.alloc();
        js_sql_open_image(handle, fs_path).map_err(|e| CoreError::Sql(js_err_string(e)))?;
        Ok(Box::new(JsScratch {
            backend: JsSqlBackend::new(handle),
        }))
    }

    fn open_memory(&self) -> CoreResult<Box<dyn browser_library::ScratchDb>> {
        let handle = self.alloc();
        js_sql_open_memory(handle).map_err(|e| CoreError::Sql(js_err_string(e)))?;
        Ok(Box::new(JsScratch {
            backend: JsSqlBackend::new(handle),
        }))
    }

    fn serialize_library(&self) -> CoreResult<Vec<u8>> {
        js_sql_serialize(self.library).map_err(|e| CoreError::Sql(js_err_string(e)))
    }
}

fn decode_request(meta_json: &str, body: &[u8]) -> Result<zn_core::types::ApiRequest, JsValue> {
    let mut req: zn_core::types::ApiRequest = serde_json::from_str(meta_json).map_err(to_js_error)?;
    if !body.is_empty() {
        req.body = Some(body.to_vec());
    }
    Ok(req)
}

/// The connector's saves (`saveItems`, `saveSnapshot`, `saveSingleFile`, `saveAttachment`, `saveStandaloneAttachment`,
/// `saveAttachmentFromResolver`, `getRecognizedItem`, `hasAttachmentResolvers`, `updateSession`, `getSelectedCollection`, `import`,
/// `installStyle`, the save popup's `sessionItems` / `trashSession` / `cancelSession`) and `/api/ui/selection`, run over the library.
/// `meta_json` is the request without its body (`{method, path, query, headers}`), `body` the body bytes, `now_ms` is `Date.now()`.
/// `None` for a request this module does not serve. Attachment files go to the file store under `/opfs/zinc/storage/<KEY>/`.
#[wasm_bindgen]
pub fn wasm_connector_request(
    db_handle: u32,
    meta_json: &str,
    body: &[u8],
    now_ms: f64,
) -> Result<Option<String>, JsValue> {
    let req = decode_request(meta_json, body)?;
    let db = JsSqlBackend::new(db_handle);
    let env = browser_library::Env {
        db: &db,
        fs: &JsFsBackend,
        now_ms: now_ms as i64,
    };
    match browser_library::connector_request(&env, &req) {
        Some(res) => serde_json::to_string(&res).map(Some).map_err(to_js_error),
        None => Ok(None),
    }
}

/// `/api/browser/import/*` and `/api/browser/empty`, answered as `{status, headers, body}` (same arguments as `wasm_connector_request`).
#[wasm_bindgen]
pub fn wasm_browser_api(
    db_handle: u32,
    meta_json: &str,
    body: &[u8],
    now_ms: f64,
) -> Result<String, JsValue> {
    let req = decode_request(meta_json, body)?;
    let db = JsSqlBackend::new(db_handle);
    let env = browser_library::Env {
        db: &db,
        fs: &JsFsBackend,
        now_ms: now_ms as i64,
    };
    let host = JsDbHost::new(db_handle);
    let res = browser_library::browser_api(&env, &host, &req);
    serde_json::to_string(&res).map_err(to_js_error)
}

static LAST_EXPORT_SUMMARY: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// `GET /api/browser/export`: the library as one zip (`library.sqlite` plus `storage/<KEY>/<file>`). The summary JSON for the
/// `X-Zinc-Export` header is read next with `wasm_browser_export_summary`.
#[wasm_bindgen]
pub fn wasm_browser_export(db_handle: u32, now_ms: f64) -> Result<Vec<u8>, JsValue> {
    let db = JsSqlBackend::new(db_handle);
    let env = browser_library::Env {
        db: &db,
        fs: &JsFsBackend,
        now_ms: now_ms as i64,
    };
    let host = JsDbHost::new(db_handle);
    let (zip, summary) = browser_library::export_library_zip(&env, &host).map_err(to_js_error)?;
    *LAST_EXPORT_SUMMARY.lock().unwrap_or_else(|e| e.into_inner()) = summary;
    Ok(zip)
}

#[wasm_bindgen]
pub fn wasm_browser_export_summary() -> String {
    LAST_EXPORT_SUMMARY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Index the next saved attachment for full-text search (the worker calls this after it has answered a save, until it returns 0).
/// Answers how many attachments are still waiting.
#[wasm_bindgen]
pub fn wasm_extract_next(db_handle: u32, now_ms: f64) -> u32 {
    let db = JsSqlBackend::new(db_handle);
    let env = browser_library::Env {
        db: &db,
        fs: &JsFsBackend,
        now_ms: now_ms as i64,
    };
    browser_library::extract_next(&env) as u32
}

#[wasm_bindgen]
pub fn wasm_pending_extractions() -> u32 {
    browser_library::pending_extractions() as u32
}

// ---- EPUB 2/3 & HTML Web Snapshot Reader (zn-epub) --------------------------

/// Parses an EPUB 2 or EPUB 3 archive and returns its JSON summary
/// (`opfPath`, `version`, `metadata`, `manifest`, `spine`, `toc`, `coverHref`, `pageProgressionDirection`).
#[wasm_bindgen]
pub fn wasm_parse_epub_metadata(bytes: &[u8]) -> Result<String, JsValue> {
    let book = zn_epub::parse_epub(bytes).map_err(to_js_error)?;
    serde_json::to_string(&book.summary()).map_err(to_js_error)
}

/// Safely reads a normalized entry from an EPUB/ZIP archive (rejecting traversal & zip bombs).
#[wasm_bindgen]
pub fn wasm_read_epub_entry(bytes: &[u8], path: &str) -> Result<Vec<u8>, JsValue> {
    let archive = zn_epub::ZipArchive::from_bytes(bytes).map_err(to_js_error)?;
    archive
        .read_bytes_case_insensitive(path)
        .map_err(to_js_error)
}

/// Decodes raw HTML web-snapshot bytes (BOM, `Content-Type`, or `<meta charset>`) and
/// returns hardened, CSP-protected HTML safe for sandboxed iframe rendering.
#[wasm_bindgen]
pub fn wasm_sanitize_snapshot(bytes: &[u8], content_type: Option<String>) -> String {
    let decoded = zn_epub::decode_snapshot_bytes(bytes, content_type.as_deref());
    zn_epub::sanitize_snapshot_html(&decoded.html, &zn_epub::SnapshotSanitizeOptions::default())
        .html
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_sql_params_including_blobs() {
        let params = vec![
            SqlValue::Null,
            SqlValue::Integer(-42),
            SqlValue::Real(3.5),
            SqlValue::Text("café".to_owned()),
            SqlValue::Blob(vec![0, 127, 255]),
        ];
        let json = encode_params_json(&params).unwrap();
        assert_eq!(json, r#"[null,-42,3.5,"café",[0,127,255]]"#);
    }

    #[test]
    fn decodes_plain_and_sqlrow_formats() {
        let plain = r#"[{"id":1,"name":"My Library","flag":true,"empty":null,"raw":[1,2,3]}]"#;
        let rows = decode_rows_json(plain).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get_i64("id"), Some(1));
        assert_eq!(rows[0].get_str("name"), Some("My Library"));
        assert_eq!(rows[0].get_i64("flag"), Some(1));
        assert_eq!(rows[0].get("empty"), Some(&SqlValue::Null));
        assert_eq!(rows[0].get_blob("raw"), Some(&[1u8, 2, 3][..]));

        let wrapped = r#"[{"cols":[["id",7],["blob",{"__blob__":[9,8]}]]}]"#;
        let rows2 = decode_rows_json(wrapped).unwrap();
        assert_eq!(rows2[0].get_i64("id"), Some(7));
        assert_eq!(rows2[0].get_blob("blob"), Some(&[9u8, 8][..]));

        // A plain object with a non-SqlRow `cols` column must not be confused with SqlRow wrapper.
        let literal_cols = r#"[{"cols":42}]"#;
        let rows3 = decode_rows_json(literal_cols).unwrap();
        assert_eq!(rows3[0].get_i64("cols"), Some(42));
    }

    #[test]
    fn decodes_query_errors_and_exec_batch_results() {
        let err = decode_rows_json(r#"{"error":"syntax error"}"#).unwrap_err();
        assert!(err.to_string().contains("syntax error"));
        assert!(decode_rows_json("not json").is_err());

        assert!(parse_exec_batch_result("").is_ok());
        assert!(parse_exec_batch_result(r#"{"ok":true}"#).is_ok());
        assert!(parse_exec_batch_result(r#"{"error":"constraint failed"}"#).is_err());
        assert!(parse_exec_batch_result("SQLITE_BUSY").is_err());
    }

    #[test]
    fn coarse_phase1_exports_smoke_test() {
        assert!(schema_version() >= 6);
        assert_eq!(detect_format("@article{k, title={T}}").as_deref(), Some("bibtex"));
        let bib = parse_bibtex_json("@article{a, title={Hello World}, year={2024}}");
        assert!(bib.contains("Hello World"));
        let html = extract_html_text_json("<p>Axolotl &amp; Quokka</p>", None);
        let v: Value = serde_json::from_str(&html).unwrap();
        assert_eq!(v["text"], "Axolotl & Quokka");
        assert!(preprint_server_json(r#"{"url":"https://arxiv.org/abs/2401.00001"}"#).contains("arXiv"));
    }

    #[test]
    fn pdf_extraction_smoke_and_rejects_garbage() {
        let res = zn_core::extract::pdf_hayro::extract_pdf_text_json(b"not a pdf", None, None);
        assert!(res.is_err());
    }

    #[test]
    fn notes_html_markdown_and_plain_text_exports() {
        let md = html_to_markdown("<h1>Methods</h1><p>Alpha <strong>beta</strong>.</p>");
        assert_eq!(md, "# Methods\n\nAlpha **beta**.");

        let html = markdown_to_html(&md);
        assert!(html.contains("<h1>Methods</h1>"));
        assert!(html.contains("<strong>beta</strong>"));

        let batch = zn_core::notes::batch_html_to_markdown_json(r#"["<p>One</p>","<p>Two</p>"]"#)
            .unwrap();
        let parsed_batch: Vec<String> = serde_json::from_str(&batch).unwrap();
        assert_eq!(parsed_batch, vec!["One", "Two"]);

        let (plain, title) = zn_core::notes::note_plain_text_and_title(
            "<h1>Study Summary</h1><p>Key result &amp; detail.</p>",
        );
        assert_eq!(title, "Study Summary");
        assert_eq!(plain, "Study Summary Key result & detail.");
    }

    #[test]
    fn hayagriva_csl_formatting_smoke_test() {
        let minimal_style = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Mini Author-Year</title>
    <id>http://example.org/mini-author-year</id>
    <updated>2026-01-01T00:00:00+00:00</updated>
  </info>
  <citation>
    <layout prefix="(" suffix=")" delimiter="; ">
      <names variable="author"><name form="short"/></names>
      <date variable="issued" prefix=", "><date-part name="year"/></date>
    </layout>
  </citation>
  <bibliography>
    <layout suffix=".">
      <names variable="author"><name/></names>
      <text variable="title" prefix=". "/>
    </layout>
  </bibliography>
</style>"#;
        let minimal_locale = r#"<?xml version="1.0" encoding="utf-8"?>
<locale xmlns="http://purl.org/net/xbiblio/csl" version="1.0" xml:lang="en-US">
  <terms><term name="and">and</term></terms>
</locale>"#;
        let req = serde_json::json!({
            "styleXml": minimal_style,
            "locales": { "en-US": minimal_locale },
            "lang": "en-US",
            "items": [{
                "id": "ITEM1",
                "type": "article-journal",
                "title": "Pure Rust Citations in WASM",
                "author": [{ "family": "Lovelace", "given": "Ada" }],
                "issued": { "date-parts": [[2026]] }
            }],
            "mode": "citation",
            "formats": ["text"]
        });
        let out_json = zn_core::cite::hayagriva_format_json(&req.to_string()).unwrap();
        let out: Value = serde_json::from_str(&out_json).unwrap();
        assert_eq!(out["text"].as_str(), Some("(Lovelace, 2026)"));
        hayagriva_clear_cache();
    }

    #[test]
    fn pdf_annotations_roundtrip_smoke_test() {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let o1 = pdf.len();
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let o2 = pdf.len();
        pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 3 0 R ] /Count 1 >>\nendobj\n");
        let o3 = pdf.len();
        pdf.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n",
        );
        let xref = pdf.len();
        pdf.extend_from_slice(
            format!(
                "xref\n0 4\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n{o3:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let annots = r##"[{"id":"HL1","type":"highlight","comment":"WASM roundtrip","color":"#ffd400","position":{"pageIndex":0,"rects":[[72,700,240,714]]},"authorName":"Zinc","dateModified":"2026-11-28T00:00:00Z"}]"##;
        let updated = zn_core::pdf_annot::write_pdf_annotations_json(&pdf, annots).unwrap();
        let read_json = zn_core::pdf_annot::read_pdf_annotations_json(&updated).unwrap();
        let parsed: Value = serde_json::from_str(&read_json).unwrap();
        assert_eq!(parsed["pageCount"], 1);
        assert_eq!(parsed["hasAnyAnnotations"], true);
        assert_eq!(parsed["annotations"][0]["id"], "HL1");
        assert_eq!(parsed["annotations"][0]["comment"], "WASM roundtrip");
    }

    #[test]
    fn wasm_snapshot_sanitizer_strips_scripts_and_decodes_charset() {
        let raw = b"<html><head><script>alert(1)</script></head><body onload=\"evil()\"><p>Caf\xe9</p></body></html>";
        let clean = wasm_sanitize_snapshot(raw, Some("text/html; charset=windows-1252".to_owned()));
        assert!(clean.contains("Café"));
        assert!(clean.contains(zn_epub::SNAPSHOT_CSP));
        assert!(!clean.contains("alert(1)"));
        assert!(!clean.contains("onload"));
    }
}
