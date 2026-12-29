//! Better BibTeX inside the app: citation key upkeep, pin and unpin, quick copy, settings,
//! automatic exports, the `/api/bbt/*` routes and the real host for `/better-bibtex/*`.
//!
//! Mirrors `core/src/bbt/{keys,settings,autoexport,api,cite,hooks}.ts` over the shared key
//! engine in `zn-zport::bbt_rpc`. Everything here works on a `SqlBackend`, so the app window,
//! the local HTTP server and the tests all use the same code.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Map, Value, json};
use zn_base::error::{CoreError, CoreResult};
use zn_base::http::{api_request_rejected, error_response, json_response};
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_bbt::export_bibtex::BibOptions;
use zn_bbt::formula::{MARK, compile, formula_config_from_settings, generate, valid_postfix};
use zn_bbt::text::{parse_extra, strip_citation_key_line};
use zn_db::db::items::patch_item;
use zn_db::db::keys::in_tx;
use zn_zport::bbt_rpc::{
    BbtHost, Pick, check_export_target, ensure_keys, export_better_format, flush_dirty,
    flush_dirty_with_progress, fnv1a_b36, formula_version, format_picks, gather_bbt_items, get_bbt_settings,
    refresh_keys, refresh_keys_with_progress,
};

pub use zn_bbt::types::{
    AutoExport, AutoExportOptions, AutoExportScope, AutoExportStatus, BbtExportFormat,
    BbtSettings, DoiAndUrl, KeyInfo, QuickCopyFormat,
};

use crate::connector_server::UiSelectionState;

// ---------------------------------------------------------------------------------------------
// What the window tells the local server (selection, citation style, clipboard)
// ---------------------------------------------------------------------------------------------

/// Window state the `/better-bibtex/*` endpoints use: the items selected in the list (for
/// `?selected=1` and `/export/selected`), the citation style of Quick Copy, and text a request
/// asked to be put on the clipboard (the window drains it).
#[derive(Debug, Default, Clone)]
pub struct BbtUiHints {
    pub selected_keys: Vec<String>,
    pub quick_copy_style: String,
    pub pending_clipboard: Option<String>,
}

impl crate::ServicesManager {
    /// Tell the local server which items are selected and which citation style Quick Copy uses.
    pub fn set_bbt_hints(&self, selected_keys: &[String], quick_copy_style: &str) {
        let mut h = self
            .ui_selection
            .bbt_hints
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        h.selected_keys = selected_keys.to_vec();
        h.quick_copy_style = quick_copy_style.to_owned();
    }

    /// Text a request asked to copy to the clipboard, if any (taken once).
    pub fn take_bbt_clipboard(&self) -> Option<String> {
        self.ui_selection
            .bbt_hints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending_clipboard
            .take()
    }
}

/// The host of the `/better-bibtex/*` endpoints and the JSON-RPC methods inside the app:
/// real selection, real citation formatting, the app's Quick Copy style and the clipboard.
pub struct AppBbtHost<'a> {
    state: &'a UiSelectionState,
}

impl<'a> AppBbtHost<'a> {
    pub fn new(state: &'a UiSelectionState) -> Self {
        Self { state }
    }

    fn hints(&self) -> std::sync::MutexGuard<'_, BbtUiHints> {
        self.state
            .bbt_hints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

impl BbtHost for AppBbtHost<'_> {
    fn selected_item_keys(&mut self) -> Vec<String> {
        self.hints().selected_keys.clone()
    }

    fn copy_to_clipboard(&mut self, text: &str) {
        self.hints().pending_clipboard = Some(text.to_owned());
    }

    fn quick_copy_style(&self) -> String {
        let style = self.hints().quick_copy_style.clone();
        if style.trim().is_empty() {
            "vancouver".to_owned()
        } else {
            style
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn format_cite(
        &mut self,
        db: &dyn SqlBackend,
        keys: &[String],
        style: Option<&str>,
        _locale: Option<&str>,
        mode: &str,
        format: &str,
    ) -> CoreResult<String> {
        use zn_cite_format::CiteOutputFormat;
        use zn_db::db::items::get_item_detail;

        let style = style
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.quick_copy_style());
        let mut items: Vec<Value> = Vec::with_capacity(keys.len());
        for k in keys {
            if let Some(det) = get_item_detail(db, k)? {
                let mut data = det.data;
                data.insert("key".to_owned(), Value::String(k.clone()));
                items.push(Value::Object(data));
            }
        }
        if items.is_empty() {
            return Ok(String::new());
        }
        let out_format = if format.eq_ignore_ascii_case("html") {
            CiteOutputFormat::Html
        } else {
            CiteOutputFormat::Text
        };
        let runtime = self.state.cite_runtime();
        let formatted = runtime
            .format_items(runtime.document_engine(), &style, &items, out_format)
            .map_err(|e| CoreError::http(422, e.to_string()))?;
        Ok(if mode == "citation" {
            formatted.citation
        } else {
            formatted.bibliography
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Citation keys
// ---------------------------------------------------------------------------------------------

/// The cite tools fill these in, so they use the same keys as the app and the exports.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use zn_zport::bbt_rpc::fill_stored_citation_keys;
pub use zn_zport::bbt_rpc::{get_key_infos, items_for_citekey};

const REGULAR_ITEM_FILTER: &str =
    "i.parent_key IS NULL AND i.item_type NOT IN ('note', 'attachment', 'annotation')";

/// Key and pin state of one item; `None` for notes, attachments and annotations.
pub fn key_info(db: &dyn SqlBackend, item_key: &str) -> CoreResult<Option<KeyInfo>> {
    Ok(get_key_infos(db, &[item_key.to_owned()])?
        .remove(item_key)
        .flatten())
}

/// Bring the keys of items written since the last look up to date. Returns how many were done.
pub fn flush_keys(db: &dyn SqlBackend) -> CoreResult<usize> {
    flush_dirty(db)
}

/// [`flush_keys`] that calls `on_progress(done, total)` between its small transactions.
pub fn flush_keys_with_progress<F>(db: &dyn SqlBackend, on_progress: F) -> CoreResult<usize>
where
    F: FnMut(usize, usize),
{
    flush_dirty_with_progress(db, on_progress)
}

/// How many items wait for [`flush_keys`], counted up to `limit`.
pub fn keys_waiting(db: &dyn SqlBackend, limit: usize) -> usize {
    db.query_rows(
        "SELECT count(*) AS n FROM (SELECT 1 FROM bbt_dirty LIMIT ?)",
        &[SqlValue::Integer(limit as i64)],
    )
    .ok()
    .and_then(|rows| rows.first().and_then(|row| row.get_i64("n")))
    .unwrap_or(0)
    .max(0) as usize
}

/// Key and pin state of one item as stored, without making or changing any key.
pub fn stored_key_info(db: &dyn SqlBackend, item_key: &str) -> Option<KeyInfo> {
    let rows = db
        .query_rows(
            "SELECT key, pinned FROM bbt_keys WHERE item_key = ?",
            &[SqlValue::Text(item_key.to_owned())],
        )
        .ok()?;
    let row = rows.first()?;
    Some(KeyInfo {
        key: row.get_str("key")?.to_owned(),
        pinned: row.get_i64("pinned").unwrap_or(0) != 0,
    })
}

/// Pin generated keys after their items have remained unchanged for the configured delay.
pub fn auto_pin_due(db: &dyn SqlBackend) -> CoreResult<usize> {
    let delay = get_bbt_settings(db)?.auto_pin_delay;
    if delay <= 0.0 {
        return Ok(0);
    }
    let rows = db.query_rows(
        &format!("SELECT i.key FROM items i JOIN bbt_keys k ON k.item_key = i.key
             JOIN libraries l ON l.id = i.library_id
             WHERE {REGULAR_ITEM_FILTER} AND i.deleted = 0 AND k.pinned = 0
             AND (l.id = 1 OR l.editable = 1) AND (julianday('now') - julianday(i.date_modified)) * 86400.0 >= ?"),
        &[SqlValue::Real(delay)],
    )?;
    let keys: Vec<String> = rows.iter().filter_map(|r| r.get_str("key").map(str::to_owned)).collect();
    let mut pinned = 0;
    for key in keys {
        if key_info(db, &key)?.is_some_and(|info| !info.pinned) {
            pin_key(db, &key, None)?;
            pinned += 1;
        }
    }
    Ok(pinned)
}

/// Result of one [`backfill_keys_step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackfillStep {
    /// Keys made in this step.
    pub made: usize,
    /// Nothing is left to do (or nothing more can be done).
    pub done: bool,
}

/// Make keys for up to `limit` regular items that have none yet, so the Citation Key column and
/// the key search see the whole library. Call again until `done`.
pub fn backfill_keys_step(db: &dyn SqlBackend, limit: usize) -> CoreResult<BackfillStep> {
    let rows = db.query_rows(
        &format!(
            "SELECT i.key FROM items i LEFT JOIN bbt_keys k ON k.item_key = i.key
             WHERE k.item_key IS NULL AND {REGULAR_ITEM_FILTER}
             ORDER BY i.date_added, i.rowid LIMIT ?"
        ),
        &[SqlValue::Integer(limit.max(1) as i64)],
    )?;
    let keys: Vec<String> = rows
        .iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    if keys.is_empty() {
        return Ok(BackfillStep { made: 0, done: true });
    }
    ensure_keys(db, &keys)?;
    let have = db.query_rows(
        "SELECT count(*) AS n FROM bbt_keys WHERE item_key IN (SELECT value FROM json_each(?))",
        &[SqlValue::Text(serde_json::to_string(&keys)?)],
    )?;
    let made = have
        .first()
        .and_then(|r| r.get_i64("n"))
        .unwrap_or(0)
        .max(0) as usize;
    // No progress (read-only library, formula that cannot run): stop instead of retrying forever.
    Ok(BackfillStep {
        made,
        done: made == 0,
    })
}

/// Generate keys for every regular item that has none (all steps at once).
pub fn backfill_keys(db: &dyn SqlBackend) -> CoreResult<usize> {
    let mut total = 0usize;
    loop {
        let step = backfill_keys_step(db, 500)?;
        total += step.made;
        if step.done {
            return Ok(total);
        }
    }
}

fn valid_key(raw: &str) -> CoreResult<String> {
    let k: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if k.is_empty() {
        return Err(CoreError::http(400, "citation key is empty"));
    }
    if k
        .chars()
        .any(|c| matches!(c, '{' | '}' | '(' | ')' | ',' | '=' | '#' | '%' | '\\' | '"' | '\'' | '~'))
    {
        return Err(CoreError::http(
            400,
            "citation key contains characters that are not allowed in Bib(La)TeX keys",
        ));
    }
    Ok(k)
}

fn item_data(db: &dyn SqlBackend, item_key: &str) -> CoreResult<Map<String, Value>> {
    let rows = db.query_rows(
        "SELECT data FROM items WHERE key = ?",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let row = rows
        .first()
        .ok_or_else(|| CoreError::http(404, "item not found"))?;
    let v: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
    Ok(v.as_object().cloned().unwrap_or_default())
}

fn require_key_info(db: &dyn SqlBackend, item_key: &str) -> CoreResult<KeyInfo> {
    key_info(db, item_key)?.ok_or_else(|| CoreError::http(404, "item not found"))
}

/// Pin a key: store it in the item's Citation Key field (it syncs). Without `key` the current
/// key is pinned.
pub fn pin_key(db: &dyn SqlBackend, item_key: &str, key: Option<&str>) -> CoreResult<KeyInfo> {
    let cur = match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => k.to_owned(),
        None => key_info(db, item_key)?
            .map(|i| i.key)
            .ok_or_else(|| CoreError::http(404, "item has no citation key (is it a regular item?)"))?,
    };
    let k = valid_key(&cur)?;
    let data = item_data(db, item_key)?;
    let mut patch = Map::new();
    if data.get("citationKey").and_then(Value::as_str) != Some(k.as_str()) {
        patch.insert("citationKey".to_owned(), Value::String(k));
    }
    // An old `Citation Key:` line in Extra would pin a different value: the field is the one source.
    if let Some(extra) = data.get("extra").and_then(Value::as_str)
        && !parse_extra(Some(extra)).citation_key.is_empty()
    {
        patch.insert(
            "extra".to_owned(),
            Value::String(strip_citation_key_line(extra)),
        );
    }
    if !patch.is_empty() {
        patch_item(db, item_key, &patch)?;
    }
    flush_dirty(db)?;
    require_key_info(db, item_key)
}

/// Remove the pin (field and Extra line) and make a fresh key from the formula.
pub fn unpin_key(db: &dyn SqlBackend, item_key: &str) -> CoreResult<KeyInfo> {
    let data = item_data(db, item_key)?;
    let mut patch = Map::new();
    if data
        .get("citationKey")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        patch.insert("citationKey".to_owned(), Value::String(String::new()));
    }
    if let Some(extra) = data.get("extra").and_then(Value::as_str)
        && !parse_extra(Some(extra)).citation_key.is_empty()
    {
        patch.insert(
            "extra".to_owned(),
            Value::String(strip_citation_key_line(extra)),
        );
    }
    if !patch.is_empty() {
        patch_item(db, item_key, &patch)?;
    }
    flush_dirty(db)?;
    db.execute(
        "DELETE FROM bbt_keys WHERE item_key = ? AND pinned = 1",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    refresh_keys(db, Some(&[item_key.to_owned()]))?;
    require_key_info(db, item_key)
}

/// Make the unpinned keys of `item_keys` (all regular items when `None`) again from the formula.
/// Returns how many items were visited.
pub fn refresh_citation_keys(db: &dyn SqlBackend, item_keys: Option<&[String]>) -> CoreResult<usize> {
    refresh_keys(db, item_keys)
}

/// Like [`refresh_citation_keys`], invoking `on_progress(done, total)` periodically while working.
pub fn refresh_citation_keys_with_progress<F>(
    db: &dyn SqlBackend,
    item_keys: Option<&[String]>,
    on_progress: F,
) -> CoreResult<usize>
where
    F: FnMut(usize, usize),
{
    refresh_keys_with_progress(db, item_keys, on_progress)
}

/// The stored settings (defaults for anything not stored).
pub fn settings_of(db: &dyn SqlBackend) -> BbtSettings {
    get_bbt_settings(db).unwrap_or_default()
}

/// How many generated keys come from an older formula or key options than the current ones.
pub fn stale_key_count(db: &dyn SqlBackend) -> CoreResult<i64> {
    let fv = formula_version(&get_bbt_settings(db)?);
    let rows = db.query_rows(
        "SELECT count(*) AS n FROM bbt_keys WHERE pinned = 0 AND formula <> ?",
        &[SqlValue::Text(fv)],
    )?;
    Ok(rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0))
}

// ---------------------------------------------------------------------------------------------
// Settings and formula preview
// ---------------------------------------------------------------------------------------------

/// Validate and store a partial settings object (keys as in the settings JSON, camelCase).
pub fn set_bbt_settings(db: &dyn SqlBackend, patch: &Map<String, Value>) -> CoreResult<BbtSettings> {
    if let Some(Value::String(f)) = patch.get("citekeyFormat")
        && let Err(e) = compile(f)
    {
        return Err(CoreError::http(400, format!("invalid formula: {}", e.message)));
    }
    if let Some(Value::String(p)) = patch.get("postfix")
        && !valid_postfix(p)
    {
        return Err(CoreError::http(
            400,
            "postfix must contain exactly one of %(a)s, %(A)s or %(n)s",
        ));
    }
    let defaults = serde_json::to_value(BbtSettings::default())?;
    let defaults = defaults.as_object().cloned().unwrap_or_default();
    in_tx(db, || {
        for (k, v) in patch {
            let Some(def) = defaults.get(k) else {
                return Err(CoreError::http(400, format!("unknown setting: {k}")));
            };
            let same_type = matches!(
                (def, v),
                (Value::String(_), Value::String(_))
                    | (Value::Bool(_), Value::Bool(_))
                    | (Value::Number(_), Value::Number(_))
            );
            if !same_type {
                return Err(CoreError::http(400, format!("invalid type for setting {k}")));
            }
            if k == "doiAndUrl" && !matches!(v.as_str(), Some("both" | "doi" | "url")) {
                return Err(CoreError::http(400, "doiAndUrl must be both, doi or url"));
            }
            if k == "quickCopy"
                && serde_json::from_value::<QuickCopyFormat>(v.clone()).is_err()
            {
                return Err(CoreError::http(400, "unknown quick copy format"));
            }
            if (k == "autoExportDelay" || k == "autoExportIdle" || k == "autoPinDelay")
                && !v.as_f64().is_some_and(|n| (0.0..=86400.0).contains(&n))
            {
                return Err(CoreError::http(400, format!("{k} must be 0-86400 seconds")));
            }
            db.execute(
                "INSERT INTO bbt_settings(name, value) VALUES(?, ?) ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                &[
                    SqlValue::Text(k.clone()),
                    SqlValue::Text(serde_json::to_string(v)?),
                ],
            )?;
        }
        Ok(())
    })?;
    get_bbt_settings(db)
}

/// What a formula gives (no duplicate handling), for the settings preview.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct FormulaPreview {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<isize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

fn sample_item() -> Value {
    json!({
        "key": "SAMPLE00",
        "itemType": "journalArticle",
        "title": "Deep learning for chest radiology: a systematic review",
        "creators": [
            { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
            { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" }
        ],
        "date": "2020-05-01",
        "publicationTitle": "Journal of Imaging"
    })
}

/// Check `formula` and show the key it would give `item_key` (a sample article when absent).
pub fn preview_formula(
    db: &dyn SqlBackend,
    formula: &str,
    item_key: Option<&str>,
) -> CoreResult<FormulaPreview> {
    let compiled = match compile(formula) {
        Ok(c) => c,
        Err(e) => {
            return Ok(FormulaPreview {
                ok: false,
                error: Some(e.message),
                position: Some(e.position),
                preview: None,
            });
        }
    };
    let data: Value = match item_key {
        Some(k) => db
            .query_rows(
                "SELECT data FROM items WHERE key = ?",
                &[SqlValue::Text(k.to_owned())],
            )?
            .first()
            .and_then(|r| r.get_str("data"))
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(sample_item),
        None => sample_item(),
    };
    let mut s = get_bbt_settings(db)?;
    s.citekey_format = formula.to_owned();
    let cfg = formula_config_from_settings(&s);
    Ok(match generate(&compiled, &data, &cfg) {
        Ok(g) => {
            let mut text: String = g.text.chars().filter(|&c| c != MARK).collect();
            if text.is_empty() {
                text = data
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("SAMPLE00")
                    .to_owned();
            }
            FormulaPreview {
                ok: true,
                preview: Some(text),
                ..Default::default()
            }
        }
        Err(e) => FormulaPreview {
            ok: false,
            error: Some(e.message),
            ..Default::default()
        },
    })
}

// ---------------------------------------------------------------------------------------------
// Quick Copy
// ---------------------------------------------------------------------------------------------

/// Quick Copy text of `item_keys`: their citation keys as `format` (latex, pandoc, key, biblatex,
/// textcite, org-mode, typst). Items without a key are left out.
pub fn quick_copy_text(
    db: &dyn SqlBackend,
    item_keys: &[String],
    format: &str,
    command: Option<&str>,
) -> CoreResult<String> {
    let infos = get_key_infos(db, item_keys)?;
    let picks: Vec<Pick> = item_keys
        .iter()
        .filter_map(|k| {
            infos
                .get(k)
                .and_then(|o| o.as_ref())
                .map(|info| Pick {
                    item_key: k.clone(),
                    citation_key: info.key.clone(),
                    ..Default::default()
                })
        })
        .collect();
    if picks.is_empty() {
        return Err(CoreError::http(404, "none of these items has a citation key"));
    }
    let mut params = BTreeMap::new();
    params.insert("format".to_owned(), format.to_owned());
    if let Some(c) = command.map(str::trim).filter(|c| !c.is_empty()) {
        params.insert("command".to_owned(), c.to_owned());
    }
    // Pandoc's bracketed form is [@key]; the plain form is the "textcite" format (@key).
    if format == "pandoc" {
        params.insert("brackets".to_owned(), "1".to_owned());
    }
    format_picks(&picks, &params)
}

/// The text "Copy Citation Key" puts on the clipboard, from the Quick Copy settings.
pub fn quick_copy_with_settings(db: &dyn SqlBackend, item_keys: &[String]) -> CoreResult<String> {
    let s = get_bbt_settings(db)?;
    let format = quick_copy_name(s.quick_copy);
    // The cite command only means something for the LaTeX format.
    let command = (format == "latex").then_some(s.cite_command.as_str());
    quick_copy_text(db, item_keys, &format, command)
}

/// The settings name of a Quick Copy format (`latex`, `org-mode`, ...).
pub fn quick_copy_name(f: QuickCopyFormat) -> String {
    serde_json::to_value(f)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "latex".to_owned())
}

// ---------------------------------------------------------------------------------------------
// Automatic exports
// ---------------------------------------------------------------------------------------------

/// Convert the shared Better BibTeX path check into the app's HTTP error type.
fn checked_export_path(path: &str) -> CoreResult<String> {
    let path = path.trim();
    check_export_target(path)
        .map_err(|(code, message)| CoreError::http_code(400, code.to_string(), message))?;
    Ok(path.to_owned())
}

/// Whether the first bytes of an existing file look like an export of `format` (or are empty),
/// so replacing it with an export is plausible. An arbitrary `.json` or `.yml` is not an export.
pub fn head_looks_like_export(raw: &str, format: BbtExportFormat) -> bool {
    let head = raw.trim_start_matches('\u{feff}').trim_start();
    if head.is_empty() {
        return true;
    }
    match format {
        BbtExportFormat::BetterBibtex | BbtExportFormat::BetterBiblatex => bib_head(head),
        BbtExportFormat::BetterCslJson => csl_json_head(head),
        BbtExportFormat::BetterCslYaml => csl_yaml_head(head),
    }
}

fn bib_head(mut head: &str) -> bool {
    // optional % or # comment lines, then an entry, @string, @preamble or @comment
    while head.starts_with('%') || head.starts_with('#') {
        let Some(nl) = head.find('\n') else {
            return false;
        };
        head = head[nl + 1..].trim_start();
    }
    let Some(rest) = head.strip_prefix('@') else {
        return false;
    };
    let word = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .count();
    if word == 0 {
        return false;
    }
    let after: String = rest.chars().skip(word).collect();
    matches!(after.trim_start().chars().next(), Some('{' | '('))
}

fn csl_json_head(head: &str) -> bool {
    let Some(rest) = head.strip_prefix('[') else {
        return false;
    };
    let rest = rest.trim_start();
    if rest.starts_with(']') {
        return true;
    }
    if !rest.starts_with('{') {
        return false;
    }
    ["\"id\"", "\"type\""].iter().any(|key| {
        rest.match_indices(key)
            .any(|(i, _)| rest[i + key.len()..].trim_start().starts_with(':'))
    })
}

fn csl_yaml_head(mut head: &str) -> bool {
    while head.starts_with('#') {
        let Some(nl) = head.find('\n') else {
            return false;
        };
        head = head[nl + 1..].trim_start();
    }
    let Some(rest) = head.strip_prefix("---") else {
        return false;
    };
    let Some(nl) = rest.find('\n') else {
        return false;
    };
    if !rest[..nl].trim().is_empty() {
        return false;
    }
    let body = &rest[nl + 1..];
    body.starts_with("references:") || body.contains("\nreferences:")
}

#[cfg(not(target_arch = "wasm32"))]
mod disk {
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use zn_base::error::{CoreError, CoreResult};

    pub fn exists(path: &str) -> bool {
        Path::new(path).exists()
    }

    pub fn read_all(path: &str) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    /// First bytes of a file as text (lossy), `None` when it cannot be read.
    pub fn read_head(path: &str, max: usize) -> Option<String> {
        use std::io::Read;
        let mut buf = vec![0u8; max];
        let mut f = std::fs::File::open(path).ok()?;
        let mut n = 0usize;
        while n < max {
            match f.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(_) => return None,
            }
        }
        buf.truncate(n);
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    /// Temp file in the target folder, then rename over the destination.
    pub fn write_atomic(path: &str, text: &str) -> CoreResult<()> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let target = Path::new(path);
        let dir = target
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .ok_or_else(|| CoreError::Io("export path has no folder".into()))?;
        std::fs::create_dir_all(dir).map_err(|e| CoreError::Io(e.to_string()))?;
        let tmp = dir.join(format!(
            ".{}-{}.bbt-tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let result = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, target));
        if let Err(e) = result {
            let _ = std::fs::remove_file(&tmp);
            return Err(CoreError::Io(e.to_string()));
        }
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
mod disk {
    use zn_base::error::{CoreError, CoreResult};

    pub fn exists(_path: &str) -> bool {
        false
    }
    pub fn read_all(_path: &str) -> Option<String> {
        None
    }
    pub fn read_head(_path: &str, _max: usize) -> Option<String> {
        None
    }
    pub fn write_atomic(_path: &str, _text: &str) -> CoreResult<()> {
        Err(CoreError::Unsupported(
            "automatic exports need the desktop app".into(),
        ))
    }
}

struct ExportRow {
    id: i64,
    path: String,
    format: String,
    scope_type: String,
    scope_key: Option<String>,
    trigger: String,
    options: String,
    status: String,
    error: Option<String>,
    last_export: Option<String>,
    count: Option<i64>,
    hash: Option<String>,
}

impl ExportRow {
    fn from_sql(r: &SqlRow) -> Self {
        Self {
            id: r.get_i64("id").unwrap_or(0),
            path: r.get_str("path").unwrap_or("").to_owned(),
            format: r.get_str("format").unwrap_or("").to_owned(),
            scope_type: r.get_str("scope_type").unwrap_or("library").to_owned(),
            scope_key: r.get_str("scope_key").map(str::to_owned),
            trigger: r.get_str("trigger").unwrap_or("change").to_owned(),
            options: r.get_str("options").unwrap_or("{}").to_owned(),
            status: r.get_str("status").unwrap_or("idle").to_owned(),
            error: r.get_str("error").map(str::to_owned),
            last_export: r.get_str("last_export").map(str::to_owned),
            count: r.get_i64("count"),
            hash: r.get_str("hash").map(str::to_owned),
        }
    }
}

fn read_export_row(db: &dyn SqlBackend, id: i64) -> CoreResult<ExportRow> {
    let rows = db.query_rows(
        "SELECT * FROM bbt_autoexport WHERE id = ?",
        &[SqlValue::Integer(id)],
    )?;
    rows.first()
        .map(ExportRow::from_sql)
        .ok_or_else(|| CoreError::http(404, "auto-export not found"))
}

fn to_export(db: &dyn SqlBackend, r: ExportRow) -> AutoExport {
    let scope_name = if r.scope_type == "collection" {
        db.query_rows(
            "SELECT name FROM collections WHERE key = ?",
            &[SqlValue::Text(r.scope_key.clone().unwrap_or_default())],
        )
        .ok()
        .and_then(|rows| rows.first().and_then(|x| x.get_str("name").map(str::to_owned)))
        .unwrap_or_else(|| "(deleted collection)".to_owned())
    } else {
        "My Library".to_owned()
    };
    let status = match r.status.as_str() {
        "pending" => AutoExportStatus::Pending,
        "running" => AutoExportStatus::Running,
        "done" => AutoExportStatus::Done,
        "error" => AutoExportStatus::Error,
        _ => AutoExportStatus::Idle,
    };
    AutoExport {
        id: r.id,
        path: r.path,
        format: BbtExportFormat::from_str_name(&r.format).unwrap_or(BbtExportFormat::BetterBibtex),
        scope: AutoExportScope {
            scope_type: r.scope_type,
            key: r.scope_key,
        },
        trigger: if r.trigger == "idle" { "idle" } else { "change" }.to_owned(),
        options: serde_json::from_str(&r.options).unwrap_or_default(),
        status,
        error: r.error,
        last_export: r.last_export,
        count: r.count,
        scope_name,
    }
}

/// Every automatic export, oldest first.
pub fn list_auto_exports(db: &dyn SqlBackend) -> CoreResult<Vec<AutoExport>> {
    let rows = db.query_rows("SELECT * FROM bbt_autoexport ORDER BY id", &[])?;
    Ok(rows
        .iter()
        .map(|r| to_export(db, ExportRow::from_sql(r)))
        .collect())
}

/// A new automatic export.
#[derive(Debug, Clone)]
pub struct NewAutoExport {
    pub path: String,
    /// `betterbibtex`, `betterbiblatex`, `bettercsljson` or `bettercslyaml`.
    pub format: String,
    /// `None` exports the whole library.
    pub collection_key: Option<String>,
    /// `change` (default) or `idle`.
    pub trigger: Option<String>,
    pub options: AutoExportOptions,
}

/// Add an automatic export and write its file once now.
pub fn add_auto_export(
    db: &dyn SqlBackend,
    new: NewAutoExport,
    base_dir: Option<&str>,
) -> CoreResult<AutoExport> {
    let format = BbtExportFormat::from_str_name(&new.format).ok_or_else(|| {
        CoreError::http(
            400,
            "format must be betterbibtex, betterbiblatex, bettercsljson or bettercslyaml",
        )
    })?;
    let path = checked_export_path(&new.path)?;
    if let Some(ck) = new.collection_key.as_deref() {
        let found = db.query_rows(
            "SELECT 1 AS x FROM collections WHERE key = ?",
            &[SqlValue::Text(ck.to_owned())],
        )?;
        if found.is_empty() {
            return Err(CoreError::http(404, "collection not found"));
        }
    }
    let trigger = if new.trigger.as_deref() == Some("idle") {
        "idle"
    } else {
        "change"
    };
    db.execute(
        "INSERT INTO bbt_autoexport(path, format, scope_type, scope_key, trigger, options, status)
         VALUES(?, ?, ?, ?, ?, ?, 'pending')",
        &[
            SqlValue::Text(path),
            SqlValue::Text(format.as_str().to_owned()),
            SqlValue::Text(
                if new.collection_key.is_some() {
                    "collection"
                } else {
                    "library"
                }
                .to_owned(),
            ),
            new.collection_key
                .clone()
                .map(SqlValue::Text)
                .unwrap_or(SqlValue::Null),
            SqlValue::Text(trigger.to_owned()),
            SqlValue::Text(serde_json::to_string(&new.options)?),
        ],
    )?;
    let id = db.last_insert_rowid()?;
    run_auto_export(db, id, base_dir)
}

/// Remove an automatic export (the file it wrote stays). Returns whether one was removed.
pub fn remove_auto_export(db: &dyn SqlBackend, id: i64) -> CoreResult<bool> {
    crate::live_bib_service::forget_linked_state(db, id)?;
    Ok(db.execute(
        "DELETE FROM bbt_autoexport WHERE id = ?",
        &[SqlValue::Integer(id)],
    )? > 0)
}

/// Toggle two-way `.bib` sync on an existing automatic export. Returns `true` if the export existed.
pub fn set_auto_export_bidirectional(
    db: &dyn SqlBackend,
    id: i64,
    bidirectional: bool,
) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT options FROM bbt_autoexport WHERE id = ?",
        &[SqlValue::Integer(id)],
    )?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let mut opts: AutoExportOptions =
        serde_json::from_str(row.get_str("options").unwrap_or("{}")).unwrap_or_default();
    opts.bidirectional = bidirectional;
    if !bidirectional {
        crate::live_bib_service::forget_linked_state(db, id)?;
    }
    let encoded = serde_json::to_string(&opts)?;
    Ok(db.execute(
        "UPDATE bbt_autoexport SET options = ? WHERE id = ?",
        &[SqlValue::Text(encoded), SqlValue::Integer(id)],
    )? > 0)
}

#[cfg(not(target_arch = "wasm32"))]
fn linked_bib(
    row: &ExportRow,
    format: BbtExportFormat,
    opts: &AutoExportOptions,
    base_dir: Option<&str>,
) -> crate::live_bib_service::LinkedBib {
    crate::live_bib_service::LinkedBib {
        export_id: Some(row.id),
        bib_path: std::path::PathBuf::from(&row.path),
        format,
        collection_key: row
            .scope_key
            .clone()
            .filter(|_| row.scope_type == "collection"),
        ascii: opts.ascii,
        include_notes: opts.include_notes.unwrap_or(false),
        base_dir: base_dir.map(str::to_owned),
        written_hash: row.hash.clone(),
    }
}

/// The number of items and the hash of the text written; `None` when a two-way file is still
/// being saved and has to be tried again.
fn render_and_write(
    db: &dyn SqlBackend,
    row: &ExportRow,
    base_dir: Option<&str>,
) -> CoreResult<Option<(i64, String)>> {
    let format = BbtExportFormat::from_str_name(&row.format)
        .ok_or_else(|| CoreError::http(400, "unknown export format"))?;
    let opts: AutoExportOptions = serde_json::from_str(&row.options).unwrap_or_default();
    let path = checked_export_path(&row.path)?;
    let exists = disk::exists(&path);
    // A file Zinc never wrote (no recorded hash) is only replaced when it already looks like an export.
    if exists && row.hash.is_none() {
        let looks = disk::read_head(&path, 4096)
            .is_some_and(|head| head_looks_like_export(&head, format));
        if !looks {
            return Err(CoreError::Io(
                "refusing to overwrite an existing file that is not a bibliography export".into(),
            ));
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if opts.bidirectional
        && matches!(
            format,
            BbtExportFormat::BetterBibtex | BbtExportFormat::BetterBiblatex
        )
    {
        use crate::live_bib_service::{LinkedExport, PAUSED_MESSAGE, export_linked_bib};
        return match export_linked_bib(db, &linked_bib(row, format, &opts, base_dir))? {
            LinkedExport::Written { count, hash } => {
                Ok(Some((i64::try_from(count).unwrap_or(i64::MAX), hash)))
            }
            LinkedExport::Waiting => Ok(None),
            LinkedExport::Paused => Err(CoreError::InvalidInput(PAUSED_MESSAGE.into())),
        };
    }
    let include_notes = opts.include_notes.unwrap_or(false);
    let collection = if row.scope_type == "collection" {
        row.scope_key.as_deref()
    } else {
        None
    };
    let items = gather_bbt_items(db, None, collection, include_notes, base_dir)?;
    let bib_opts = BibOptions {
        ascii: opts.ascii,
        include_notes: Some(include_notes),
    };
    let text = export_better_format(db, format, &items, &bib_opts)?;
    let hash = fnv1a_b36(&text);
    if row.hash.as_deref() != Some(hash.as_str())
        || !exists
        || disk::read_all(&path).as_deref() != Some(text.as_str())
    {
        disk::write_atomic(&path, &text)?;
    }
    Ok(Some((i64::try_from(items.len()).unwrap_or(i64::MAX), hash)))
}

/// Render the export now and write its file when the text changed (or the file is gone).
/// A failure is recorded on the export (status `error`) and returned in the result.
pub fn run_auto_export(
    db: &dyn SqlBackend,
    id: i64,
    base_dir: Option<&str>,
) -> CoreResult<AutoExport> {
    let row = read_export_row(db, id)?;
    db.execute(
        "UPDATE bbt_autoexport SET status = 'running' WHERE id = ?",
        &[SqlValue::Integer(id)],
    )?;
    match render_and_write(db, &row, base_dir) {
        Ok(None) => {
            db.execute(
                "UPDATE bbt_autoexport SET status = 'pending', error = NULL WHERE id = ?",
                &[SqlValue::Integer(id)],
            )?;
        }
        Ok(Some((count, hash))) => {
            db.execute(
                "UPDATE bbt_autoexport SET status = 'done', error = NULL,
                   last_export = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), count = ?, hash = ? WHERE id = ?",
                &[
                    SqlValue::Integer(count),
                    SqlValue::Text(hash),
                    SqlValue::Integer(id),
                ],
            )?;
        }
        Err(e) => {
            let message = match e {
                CoreError::Http { message, .. } => message,
                CoreError::Io(m) | CoreError::InvalidInput(m) | CoreError::Unsupported(m) => m,
                other => other.to_string(),
            };
            db.execute(
                "UPDATE bbt_autoexport SET status = 'error', error = ? WHERE id = ?",
                &[SqlValue::Text(message), SqlValue::Integer(id)],
            )?;
        }
    }
    Ok(to_export(db, read_export_row(db, id)?))
}

fn read_changes(db: &dyn SqlBackend) -> i64 {
    db.query_rows("SELECT value FROM bbt_state WHERE name = 'changes'", &[])
        .ok()
        .and_then(|r| r.first().and_then(|x| x.get_i64("value")))
        .unwrap_or(0)
}

/// Keeps automatic exports in step with the library without a thread of its own.
///
/// Every write to an item or collection (from any writer) bumps a counter in `bbt_state`. When
/// the counter moves, each export is scheduled for "delay" seconds ("on change") or "idle"
/// seconds ("when idle") later; each new change moves that time further out, so a burst of edits
/// gives one export. The caller drives [`Self::tick`] a few times a second.
#[derive(Debug, Default)]
pub struct AutoExportScheduler {
    seen: i64,
    started: bool,
    known: BTreeSet<i64>,
    /// export id -> change counter its last successful run rendered
    ran_at: HashMap<i64, i64>,
    /// export id -> time (milliseconds) it should run
    due: BTreeMap<i64, u64>,
    /// export id -> live bidirectional session (populated lazily only for bidirectional exports)
    live_sessions: HashMap<i64, crate::live_bib_service::LiveBibSession>,
    /// exports whose pause was already reported
    paused: BTreeSet<i64>,
    /// True after `poll_bidirectional_imports` has a tracked session for every active export.
    bidirectional_complete: bool,
}

impl AutoExportScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Earliest scheduled auto-export deadline in milliseconds, if any export is waiting.
    pub fn next_due_ms(&self) -> Option<u64> {
        self.due.values().copied().min()
    }

    /// Record that `id` was just exported by someone else (a button), so the next tick does
    /// not render it again.
    pub fn note_ran(&mut self, db: &dyn SqlBackend, id: i64) {
        self.known.insert(id);
        self.due.remove(&id);
        self.ran_at.insert(id, read_changes(db));
        self.live_sessions.remove(&id);
        self.bidirectional_complete = false;
    }

    /// Returns `true` when every active bidirectional auto-export has a tracked session and its
    /// `.bib` file still matches its last observed metadata, so callers can skip opening SQLite.
    pub fn bidirectional_files_unchanged(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.bidirectional_complete
                && !self.live_sessions.is_empty()
                && self
                    .live_sessions
                    .values()
                    .all(|session| {
                        matches!(
                            crate::live_bib_service::bib_file_stat_matches(session),
                            Ok(true)
                        )
                    })
        }
    }

    /// Polls ONLY auto-exports with `options.bidirectional == true` for external `.bib` edits
    /// using the ~1 us `stat` fast-path. Disabled and one-way auto-exports incur zero I/O overhead.
    pub fn poll_bidirectional_imports(
        &mut self,
        db: &dyn SqlBackend,
    ) -> CoreResult<Vec<(i64, crate::live_bib_service::LiveBibSyncOutcome)>> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = db;
            Ok(Vec::new())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use crate::live_bib_service::{
                LiveBibSyncOutcome, PAUSED_MESSAGE, attach_linked_bib, linked_state_rev,
                lock_linked, poll_live_bib_disk_only,
            };

            self.bidirectional_complete = false; // until all of them were looked at
            let rows = db.query_rows("SELECT * FROM bbt_autoexport ORDER BY id", &[])?;

            let mut active_ids = BTreeSet::new();
            let mut active_rows = Vec::new();
            for r in &rows {
                let raw_opts = r.get_str("options").unwrap_or("{}");
                if !raw_opts.contains("bidirectional") {
                    continue;
                }
                let opts: AutoExportOptions = serde_json::from_str(raw_opts).unwrap_or_default();
                if !opts.bidirectional {
                    continue;
                }
                let row = ExportRow::from_sql(r);
                let format = BbtExportFormat::from_str_name(&row.format)
                    .unwrap_or(BbtExportFormat::BetterBibtex);
                if !matches!(
                    format,
                    BbtExportFormat::BetterBibtex | BbtExportFormat::BetterBiblatex
                ) || row.path.is_empty()
                {
                    continue;
                }
                active_ids.insert(row.id);
                let was_paused = row.error.as_deref() == Some(PAUSED_MESSAGE);
                active_rows.push((row.id, was_paused, linked_bib(&row, format, &opts, None)));
            }

            self.live_sessions.retain(|id, _| active_ids.contains(id));
            self.paused.retain(|id| active_ids.contains(id));
            if active_rows.is_empty() {
                return Ok(Vec::new());
            }

            let expected_sessions = active_rows.len();
            let mut outcomes = Vec::new();
            for (id, was_paused, linked) in active_rows {
                let _guard = lock_linked();
                // Another export run may have moved the stored state on since last time.
                let stored = linked_state_rev(db, id)?;
                let needs_attach = self.live_sessions.get(&id).is_none_or(|s| {
                    s.bib_path != linked.bib_path
                        || s.format != linked.format
                        || s.collection_key != linked.collection_key
                        || s.rev != stored
                });
                if needs_attach {
                    let session = attach_linked_bib(db, &linked)?;
                    self.live_sessions.insert(id, session);
                }
                let Some(session) = self.live_sessions.get_mut(&id) else {
                    continue;
                };
                let outcome = poll_live_bib_disk_only(db, session)?;
                let unsaved = session.rev == 0;

                if matches!(outcome, LiveBibSyncOutcome::Paused { .. }) {
                    db.execute(
                        "UPDATE bbt_autoexport SET status = 'error', error = ?1
                         WHERE id = ?2 AND error IS NOT ?1",
                        &[
                            SqlValue::Text(PAUSED_MESSAGE.to_owned()),
                            SqlValue::Integer(id),
                        ],
                    )?;
                    if unsaved {
                        // Nothing was stored for a half-written file: start over next time.
                        self.live_sessions.remove(&id);
                    }
                    if self.paused.insert(id) {
                        outcomes.push((id, outcome));
                    }
                    continue;
                }
                self.paused.remove(&id);
                if was_paused {
                    db.execute(
                        "UPDATE bbt_autoexport SET status = 'done', error = NULL WHERE id = ?",
                        &[SqlValue::Integer(id)],
                    )?;
                }
                if matches!(outcome, LiveBibSyncOutcome::ReloadedFromDisk { .. }) {
                    self.known.insert(id);
                    self.due.remove(&id);
                    self.ran_at.insert(id, read_changes(db));
                    outcomes.push((id, outcome));
                }
            }
            self.bidirectional_complete = self.live_sessions.len() == expected_sessions;
            Ok(outcomes)
        }
    }

    /// Look for changes and run exports that are due at `now_ms`, at most `max_runs` of them.
    /// Returns the exports that ran.
    pub fn tick(
        &mut self,
        db: &dyn SqlBackend,
        now_ms: u64,
        base_dir: &dyn Fn() -> Option<String>,
        max_runs: usize,
    ) -> Vec<AutoExport> {
        let rows = match db.query_rows("SELECT id, trigger, status FROM bbt_autoexport ORDER BY id", &[]) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let current = read_changes(db);
        if !self.started {
            self.started = true;
            self.seen = current;
        }
        let ids: BTreeSet<i64> = rows.iter().filter_map(|r| r.get_i64("id")).collect();
        self.known.retain(|id| ids.contains(id));
        self.ran_at.retain(|id, _| ids.contains(id));
        self.due.retain(|id, _| ids.contains(id));
        self.live_sessions.retain(|id, _| ids.contains(id));
        self.paused.retain(|id| ids.contains(id));

        if current != self.seen {
            self.seen = current;
            let settings = get_bbt_settings(db).unwrap_or_default();
            for r in &rows {
                let Some(id) = r.get_i64("id") else { continue };
                let secs = if r.get_str("trigger") == Some("idle") {
                    settings.auto_export_idle
                } else {
                    settings.auto_export_delay
                };
                self.due.insert(id, now_ms + (secs.max(0.0) * 1000.0) as u64);
                let _ = db.execute(
                    "UPDATE bbt_autoexport SET status = 'pending' WHERE id = ? AND status <> 'error'",
                    &[SqlValue::Integer(id)],
                );
            }
        }
        // Exports this scheduler has not seen (at start, or added by another program): run now.
        for r in &rows {
            let Some(id) = r.get_i64("id") else { continue };
            if self.known.insert(id) {
                self.due.entry(id).or_insert(now_ms);
            }
        }

        let mut ran = Vec::new();
        let due_now: Vec<i64> = self
            .due
            .iter()
            .filter(|(_, at)| **at <= now_ms)
            .map(|(id, _)| *id)
            .collect();
        for id in due_now {
            if ran.len() >= max_runs.max(1) {
                break;
            }
            self.due.remove(&id);
            let Some(status) = db
                .query_rows(
                    "SELECT status FROM bbt_autoexport WHERE id = ?",
                    &[SqlValue::Integer(id)],
                )
                .ok()
                .and_then(|r| r.first().and_then(|x| x.get_str("status").map(str::to_owned)))
            else {
                self.ran_at.remove(&id);
                continue;
            };
            let counter = read_changes(db);
            if self.ran_at.get(&id) == Some(&counter) && status != "error" {
                // nothing changed since this export last ran: do not render it again
                let _ = db.execute(
                    "UPDATE bbt_autoexport SET status = 'done' WHERE id = ? AND status = 'pending'",
                    &[SqlValue::Integer(id)],
                );
                continue;
            }
            let base = base_dir();
            match run_auto_export(db, id, base.as_deref()) {
                Ok(out) => {
                    // A two-way file that is paused or still being saved is tried again.
                    if out.status == AutoExportStatus::Pending
                        || out.error.as_deref() == Some(crate::live_bib_service::PAUSED_MESSAGE)
                    {
                        self.ran_at.remove(&id);
                        self.due.insert(id, now_ms + 1000);
                        continue;
                    }
                    if out.status == AutoExportStatus::Done {
                        self.ran_at.insert(id, counter);
                    } else {
                        self.ran_at.remove(&id);
                    }
                    ran.push(out);
                }
                Err(_) => {
                    self.ran_at.remove(&id);
                }
            }
        }
        ran
    }
}

// ---------------------------------------------------------------------------------------------
// /api/bbt/* routes
// ---------------------------------------------------------------------------------------------

fn read_object(req: &ApiRequest) -> CoreResult<Map<String, Value>> {
    let bytes = req.body.as_deref().unwrap_or(&[]);
    let v: Value = serde_json::from_slice(bytes)
        .map_err(|_| CoreError::http(400, "invalid JSON body"))?;
    match v {
        Value::Object(m) => Ok(m),
        _ => Err(CoreError::http(400, "body must be an object")),
    }
}

fn required_str<'a>(b: &'a Map<String, Value>, name: &str) -> CoreResult<&'a str> {
    b.get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::http(400, format!("{name} is required")))
}

fn string_list(v: Option<&Value>, name: &str) -> CoreResult<Vec<String>> {
    let Some(Value::Array(arr)) = v else {
        return Err(CoreError::http(400, format!("{name} must be an array of strings")));
    };
    arr.iter()
        .map(|x| {
            x.as_str()
                .map(str::to_owned)
                .ok_or_else(|| CoreError::http(400, format!("{name} must be an array of strings")))
        })
        .collect()
}

fn api_route(db: &dyn SqlBackend, req: &ApiRequest, route: &str) -> CoreResult<ApiResponse> {
    let method = req.method.to_ascii_uppercase();
    match route {
        "settings" => {
            if method == "GET" {
                return Ok(json_response(200, &get_bbt_settings(db)?));
            }
            if !matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let b = read_object(req)?;
            let patch = match b.get("patch") {
                Some(Value::Object(p)) => p.clone(),
                _ => b,
            };
            let settings = set_bbt_settings(db, &patch)?;
            Ok(json_response(
                200,
                &json!({ "settings": settings, "staleKeys": stale_key_count(db)?, "formulaError": null }),
            ))
        }
        "formula" if method == "POST" => {
            let b = read_object(req)?;
            let formula = b
                .get("formula")
                .and_then(Value::as_str)
                .ok_or_else(|| CoreError::http(400, "formula is required"))?;
            let preview = preview_formula(db, formula, b.get("itemKey").and_then(Value::as_str))?;
            Ok(json_response(200, &preview))
        }
        "keys" if method == "GET" => {
            let items: Vec<String> = req
                .query
                .get("items")
                .map(|s| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if items.len() > 5000 {
                return Err(CoreError::http(400, "too many items"));
            }
            Ok(json_response(200, &json!({ "keys": get_key_infos(db, &items)? })))
        }
        "pin" if method == "POST" => {
            let b = read_object(req)?;
            let key = b.get("key").and_then(Value::as_str);
            Ok(json_response(200, &pin_key(db, required_str(&b, "itemKey")?, key)?))
        }
        "unpin" if method == "POST" => {
            let b = read_object(req)?;
            Ok(json_response(200, &unpin_key(db, required_str(&b, "itemKey")?)?))
        }
        "refresh" if method == "POST" => {
            let b = read_object(req)?;
            let items = match b.get("items") {
                None | Some(Value::Null) => None,
                v => Some(string_list(v, "items")?),
            };
            let updated = refresh_citation_keys(db, items.as_deref())?;
            Ok(json_response(200, &json!({ "updated": updated })))
        }
        "cite" if method == "POST" => {
            let b = read_object(req)?;
            let items = string_list(b.get("items"), "items")?;
            let s = get_bbt_settings(db)?;
            let format = b
                .get("format")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| quick_copy_name(s.quick_copy));
            let command = b
                .get("command")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .or_else(|| (format == "latex").then(|| s.cite_command.clone()));
            let text = quick_copy_text(db, &items, &format, command.as_deref())?;
            Ok(json_response(200, &json!({ "text": text })))
        }
        "autoexports" => {
            if method == "GET" {
                return Ok(json_response(200, &json!({ "exports": list_auto_exports(db)? })));
            }
            if method != "POST" {
                return Err(CoreError::http(405, "method not allowed"));
            }
            let b = read_object(req)?;
            let collection_key = match b.get("scope") {
                None | Some(Value::Null) => None,
                Some(Value::Object(s)) => match s.get("type").and_then(Value::as_str) {
                    Some("library") | None => None,
                    Some("collection") => Some(
                        s.get("key")
                            .and_then(Value::as_str)
                            .filter(|k| !k.is_empty())
                            .ok_or_else(|| CoreError::http(404, "collection not found"))?
                            .to_owned(),
                    ),
                    Some(_) => {
                        return Err(CoreError::http(400, "scope.type must be library or collection"));
                    }
                },
                Some(_) => return Err(CoreError::http(400, "scope must be an object")),
            };
            let options: AutoExportOptions = b
                .get("options")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| CoreError::http(400, "options must be an object"))?
                .unwrap_or_default();
            let created = add_auto_export(
                db,
                NewAutoExport {
                    path: required_str(&b, "path")?.to_owned(),
                    format: required_str(&b, "format")?.to_owned(),
                    collection_key,
                    trigger: b.get("trigger").and_then(Value::as_str).map(str::to_owned),
                    options,
                },
                None,
            )?;
            Ok(json_response(200, &created))
        }
        "autoexports/remove" if method == "POST" => {
            let b = read_object(req)?;
            let id = b.get("id").and_then(Value::as_i64).unwrap_or(-1);
            Ok(json_response(200, &json!({ "removed": remove_auto_export(db, id)? })))
        }
        "autoexports/run" if method == "POST" => {
            let b = read_object(req)?;
            let id = b.get("id").and_then(Value::as_i64).unwrap_or(-1);
            Ok(json_response(200, &run_auto_export(db, id, None)?))
        }
        _ => Ok(json_response(404, &json!({ "error": "not found" }))),
    }
}

/// Handle `/api/bbt/*` (except `/api/bbt/rpc`, which is the JSON-RPC route). Returns `None`
/// for other paths. The caller (the local server) registers the route.
pub fn handle_bbt_api(db: &dyn SqlBackend, req: &ApiRequest) -> Option<ApiResponse> {
    let rest = req.path.strip_prefix("/api/bbt/")?;
    let route = rest.trim_end_matches('/');
    if route == "rpc" {
        return None;
    }
    if let Some(rejected) = api_request_rejected(req) {
        return Some(rejected);
    }
    Some(api_route(db, req, route).unwrap_or_else(|e| error_response(&e)))
}

// ---------------------------------------------------------------------------------------------
// Tests that need no window
// ---------------------------------------------------------------------------------------------

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "bbt_service_parity_tests.rs"]
mod parity_tests;

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn export_targets_are_checked() {
        assert!(check_export_target("/home/me/refs.bib").is_ok());
        assert!(check_export_target("C:\\Users\\me\\refs.json").is_ok());
        for bad in [
            "refs.bib",
            "/home/me/refs.exe",
            "/etc/refs.bib",
            "C:\\Windows\\refs.bib",
            "C:\\Users\\me\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\a.txt",
            "/home/me/.ssh/refs.bib",
            "//server/share/refs.bib",
            "/home/me/../refs.bib",
        ] {
            assert!(check_export_target(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn existing_files_must_look_like_exports() {
        let bib = BbtExportFormat::BetterBibtex;
        assert!(head_looks_like_export("", bib));
        assert!(head_looks_like_export("% comment\n@article{a,\n}", bib));
        assert!(!head_looks_like_export("print('hello')", bib));
        assert!(head_looks_like_export(
            "[{\"id\": \"a\", \"type\": \"book\"}]",
            BbtExportFormat::BetterCslJson
        ));
        assert!(!head_looks_like_export("{\"name\": 1}", BbtExportFormat::BetterCslJson));
        assert!(head_looks_like_export(
            "---\nreferences:\n- id: a\n",
            BbtExportFormat::BetterCslYaml
        ));
        assert!(!head_looks_like_export("key: value\n", BbtExportFormat::BetterCslYaml));
    }

    #[test]
    fn settings_are_validated_and_stored() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut bad = Map::new();
        bad.insert("citekeyFormat".into(), json!("shorttitle("));
        assert!(set_bbt_settings(&db, &bad).is_err());
        let mut ok = Map::new();
        ok.insert("citekeyFormat".into(), json!("auth.lower + year"));
        ok.insert("quickCopy".into(), json!("pandoc"));
        let s = set_bbt_settings(&db, &ok).unwrap();
        assert_eq!(s.citekey_format, "auth.lower + year");
        assert_eq!(s.quick_copy, QuickCopyFormat::Pandoc);
        let mut unknown = Map::new();
        unknown.insert("nope".into(), json!(true));
        assert!(set_bbt_settings(&db, &unknown).is_err());
    }
    #[test]
    fn app_host_uses_published_selection_style_and_clipboard() {
        use zn_zport::bbt_rpc::BbtHost;

        let state = crate::connector_server::UiSelectionState::new();
        *state.bbt_hints.lock().unwrap() = BbtUiHints {
            selected_keys: vec!["ITEM1".to_owned()],
            quick_copy_style: "apa".to_owned(),
            pending_clipboard: None,
        };
        let mut host = AppBbtHost::new(&state);
        assert_eq!(host.selected_item_keys(), vec!["ITEM1"]);
        assert_eq!(host.quick_copy_style(), "apa");
        host.copy_to_clipboard("copied text");
        assert_eq!(
            state.bbt_hints.lock().unwrap().pending_clipboard.as_deref(),
            Some("copied text")
        );
    }

    fn two_way(path: &std::path::Path) -> NewAutoExport {
        NewAutoExport {
            path: path.to_string_lossy().into_owned(),
            format: "betterbibtex".into(),
            collection_key: None,
            trigger: None,
            options: AutoExportOptions {
                bidirectional: true,
                ..Default::default()
            },
        }
    }

    fn doe_library() -> (RusqliteBackend, String) {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let item = json!({
            "itemType": "journalArticle",
            "title": "library title",
            "citationKey": "doe2020",
            "creators": [{ "creatorType": "author", "firstName": "Jane", "lastName": "Doe" }],
            "date": "2020",
        });
        let made = zn_db::db::items::create_item(
            &db,
            item.as_object().unwrap(),
            None,
            Default::default(),
        )
        .unwrap();
        let key = made.data["key"].as_str().unwrap().to_owned();
        (db, key)
    }

    fn temp_bib(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("zn-bbt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("refs.bib")
    }

    #[test]
    fn the_first_two_way_export_drops_nothing_from_a_hand_written_file() {
        let (db, key) = doe_library();
        let path = temp_bib("first-export");
        let original = "@article{doe2020,\n  title = {my title},\n  author = {Doe, Jane},\n  year = {2020},\n  abstract = {typed by hand}\n}\n\n@book{handonly,\n  title = {not in the library},\n  year = {1999}\n}\n";
        std::fs::write(&path, original).unwrap();

        let ae = add_auto_export(&db, two_way(&path), None).unwrap();
        assert_eq!(ae.status, AutoExportStatus::Done);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(item_data(&db, &key).unwrap().get("abstractNote").is_none());

        let patch = json!({ "title": "changed in zinc" });
        patch_item(&db, &key, patch.as_object().unwrap()).unwrap();
        run_auto_export(&db, ae.id, None).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for kept in ["changed in zinc", "typed by hand", "@book{handonly"] {
            assert!(text.contains(kept), "{text}");
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_two_way_export_waits_while_the_file_is_unfinished_and_says_so_once() {
        use crate::live_bib_service::{LiveBibSyncOutcome, PAUSED_MESSAGE};

        let (db, key) = doe_library();
        let path = temp_bib("paused");
        let ae = add_auto_export(&db, two_way(&path), None).unwrap();
        let whole = std::fs::read_to_string(&path).unwrap();
        let broken = &whole[..whole.len() - 3];
        std::fs::write(&path, broken).unwrap();
        let patch = json!({ "title": "changed in zinc" });
        patch_item(&db, &key, patch.as_object().unwrap()).unwrap();

        let paused = run_auto_export(&db, ae.id, None).unwrap();
        assert_eq!(paused.error.as_deref(), Some(PAUSED_MESSAGE));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

        let mut sched = AutoExportScheduler::new();
        let told = sched.poll_bidirectional_imports(&db).unwrap();
        assert!(matches!(
            told.as_slice(),
            [(_, LiveBibSyncOutcome::Paused { .. })]
        ));
        assert!(sched.poll_bidirectional_imports(&db).unwrap().is_empty());

        std::fs::write(&path, &whole).unwrap();
        assert!(sched.poll_bidirectional_imports(&db).unwrap().is_empty());
        assert_eq!(list_auto_exports(&db).unwrap()[0].error, None);
        run_auto_export(&db, ae.id, None).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("changed in zinc")
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn bidirectional_auto_export_merges_and_polls_external_imports() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use zn_db::db::items::{CreateItemOptions, create_item};

        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-bbt-bidir-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("linked.bib");
        let path_str = path.to_string_lossy().into_owned();

        // Backwards-compatible default when `bidirectional` is omitted from JSON.
        let legacy: AutoExportOptions = serde_json::from_str(r#"{"ascii":true}"#).unwrap();
        assert!(!legacy.bidirectional);

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut item = Map::new();
        item.insert("itemType".into(), json!("journalArticle"));
        item.insert("title".into(), json!("Surgical merge test"));
        item.insert("citationKey".into(), json!("smith2020"));
        item.insert(
            "creators".into(),
            json!([{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }]),
        );
        item.insert("date".into(), json!("2020"));
        let _ = create_item(&db, &item, None, CreateItemOptions::default()).unwrap();

        std::fs::write(
            &path,
            concat!(
                "% Keep this header\n\n",
                "@article{smith2020,\n",
                "  title = {Old title},\n",
                "  author = {Smith, Ann},\n",
                "  year = {2020},\n",
                "  bdsk-url-1 = {https://example.com/keep}\n",
                "}\n"
            ),
        )
        .unwrap();

        let ae = add_auto_export(
            &db,
            NewAutoExport {
                path: path_str,
                format: "betterbibtex".into(),
                collection_key: None,
                trigger: None,
                options: AutoExportOptions {
                    bidirectional: true,
                    ..Default::default()
                },
            },
            None,
        )
        .unwrap();
        assert_eq!(ae.status, AutoExportStatus::Done);
        assert!(ae.options.bidirectional);

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("% Keep this header"), "{written}");
        // The first two-way export leaves a hand-written value alone.
        assert!(written.contains("Old title"), "{written}");
        assert!(
            written.contains("bdsk-url-1 = {https://example.com/keep}"),
            "{written}"
        );

        let mut sched = AutoExportScheduler::new();
        assert!(!sched.bidirectional_files_unchanged());
        // First poll attaches the session cleanly.
        assert!(sched.poll_bidirectional_imports(&db).unwrap().is_empty());
        // Idle poll can skip opening SQLite via the stat fast-path.
        assert!(sched.bidirectional_files_unchanged());
        assert!(sched.poll_bidirectional_imports(&db).unwrap().is_empty());

        // External disk addition is imported on next poll.
        let with_ext = format!(
            "{written}\n@article{{ext2024,\n  title = {{Added from disk}},\n  author = {{Lee, Kai}},\n  year = {{2024}}\n}}\n"
        );
        std::fs::write(&path, with_ext).unwrap();
        assert!(!sched.bidirectional_files_unchanged());
        let imported = sched.poll_bidirectional_imports(&db).unwrap();
        assert_eq!(
            imported,
            vec![(
                ae.id,
                crate::live_bib_service::LiveBibSyncOutcome::ReloadedFromDisk {
                    added: 1,
                    updated: 0,
                    removed: 0,
                    kept: 0,
                }
            )]
        );
        // Immediate next poll does not loop.
        assert!(sched.poll_bidirectional_imports(&db).unwrap().is_empty());

        // Toggling off disables polling and cleans up session.
        assert!(set_auto_export_bidirectional(&db, ae.id, false).unwrap());
        assert!(!set_auto_export_bidirectional(&db, 999_999, true).unwrap());
        assert!(sched.poll_bidirectional_imports(&db).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
