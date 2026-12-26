//! Better BibTeX local HTTP endpoints (`/better-bibtex/*`), JSON-RPC 2.0, CAYW, and key management.
//!
//! Mirrors `core/src/bbt/{rpc,http,cite,keys,settings}.ts` over `SqlBackend` + `FsBackend`.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use zn_bbt::export_bibtex::{
    export_better_bib, export_better_csl_json, export_better_csl_yaml, item_to_csl, BbtExportItem,
    BibOptions,
};
use zn_bbt::formula::{
    compile, format_postfix, formula_config_from_settings, generate, pinned_key_of, valid_postfix,
    Compiled, FormulaConfig, MARK,
};
use zn_bbt::text::TexFlavor;
use zn_bbt::types::{BbtExportFormat, BbtSettings, KeyInfo};
use zn_db::db::collections::{
    add_items_to_collection, create_collection, remove_items_from_collection,
    CreateCollectionOptions,
};
use zn_db::db::keys::in_tx;
use zn_db::db::libraries::USER_LIBRARY;
use zn_db::migrations::rebuild_quick_index;
use zn_base::error::{CoreError, CoreResult};
use zn_db::files::storage::resolve_stored_path_with_base;
use zn_base::http::{header, text_response};
use zn_base::traits::{FsBackend, SqlBackend, SqlValue};
use zn_base::types::{ApiRequest, ApiResponse};
use zn_base::util::os_open::is_absolute as os_is_absolute;

const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMETERS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const PARSE_ERROR: i64 = -32700;
const LIBRARY_NAME: &str = "My Library";
const PROTECTED_EXPORT_DIRS: &[&str] = &[
    "c:/windows",
    "c:/program files",
    "c:/program files (x86)",
    "c:/programdata",
    "c:/system volume information",
    "/etc",
    "/bin",
    "/sbin",
    "/usr",
    "/boot",
    "/lib",
    "/lib64",
    "/proc",
    "/sys",
    "/dev",
    "/system",
    "/library",
    "/private/etc",
];
const PROTECTED_EXPORT_FRAGMENTS: &[&str] = &[
    "/start menu/",
    "/startup/",
    "/appdata/roaming/microsoft/",
    "/.ssh/",
    "/.gnupg/",
    "/.config/autostart/",
];

// -----------------------------------------------------------------------------
// Host hooks (selection, interactive CAYW picker, clipboard, CSL formatting)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pick {
    pub item_key: String,
    pub citation_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppress_author: Option<bool>,
}

pub trait BbtHost {
    fn selected_item_keys(&mut self) -> Vec<String> {
        Vec::new()
    }
    fn has_picker(&self) -> bool {
        false
    }
    fn pick_interactively(
        &mut self,
        _format: &str,
        _params: &BTreeMap<String, String>,
    ) -> Option<Vec<Pick>> {
        None
    }
    fn copy_to_clipboard(&mut self, _text: &str) {}
    fn format_cite(
        &mut self,
        _db: &dyn SqlBackend,
        _keys: &[String],
        _style: Option<&str>,
        _locale: Option<&str>,
        _mode: &str,
        _format: &str,
    ) -> CoreResult<String> {
        Err(CoreError::Unsupported(
            "citation formatting requires citeproc host".into(),
        ))
    }
    fn quick_copy_style(&self) -> String {
        "vancouver".to_owned()
    }
    fn base_dir(&self) -> Option<String> {
        None
    }
}

#[derive(Debug, Default)]
pub struct NoopBbtHost;
impl BbtHost for NoopBbtHost {}

// -----------------------------------------------------------------------------
// Settings & BBT key management (settings.ts + keys.ts)
// -----------------------------------------------------------------------------

pub fn get_bbt_settings(db: &dyn SqlBackend) -> CoreResult<BbtSettings> {
    let mut map = match serde_json::to_value(BbtSettings::default())? {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    // `liveBib.*` rows hold two-way sync state, which can be large and is not a setting.
    if let Ok(rows) = db.query_rows(
        "SELECT name, value FROM bbt_settings WHERE name NOT LIKE 'liveBib.%'",
        &[],
    ) {
        for r in rows {
            let Some(name) = r.get_str("name") else {
                continue;
            };
            let Some(raw) = r.get_str("value") else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            if let Some(cur) = map.get(name) {
                let same_type = matches!(
                    (cur, &v),
                    (Value::String(_), Value::String(_))
                        | (Value::Bool(_), Value::Bool(_))
                        | (Value::Number(_), Value::Number(_))
                );
                if same_type {
                    map.insert(name.to_owned(), v);
                }
            }
        }
    }
    Ok(serde_json::from_value(Value::Object(map)).unwrap_or_default())
}

pub fn fnv1a_b36(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    if h == 0 {
        return "0".to_owned();
    }
    let mut n = h;
    let mut buf = Vec::new();
    while n > 0 {
        let d = (n % 36) as u8;
        buf.push(if d < 10 { b'0' + d } else { b'a' + (d - 10) });
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_else(|_| "0".to_owned())
}

pub fn formula_version(s: &BbtSettings) -> String {
    let arr = json!([
        s.citekey_format,
        s.citekey_fold,
        s.citekey_unsafe_chars,
        s.skip_words,
        s.postfix,
        s.key_case_insensitive
    ]);
    fnv1a_b36(&arr.to_string())
}

fn data_hash(d: &Map<String, Value>) -> String {
    let mut rest = Map::new();
    for (k, v) in d {
        if matches!(
            k.as_str(),
            "dateModified" | "version" | "tags" | "collections" | "relations" | "deleted" | "inPublications"
        ) {
            continue;
        }
        rest.insert(k.clone(), v.clone());
    }
    fnv1a_b36(&Value::Object(rest).to_string())
}

fn cannot_write(db: &dyn SqlBackend) -> bool {
    db.query_rows("PRAGMA query_only", &[])
        .ok()
        .and_then(|r| r.first().and_then(|x| x.get_i64("query_only")))
        == Some(1)
}

/// Whether another item of the same library holds a citation key.
/// `CROSS JOIN` makes SQLite start from the key's index. A plain `JOIN` let it start from
/// `items_by_library` and walk the whole library for every key it tried.
const TAKEN_SQL: &str = "SELECT k.key FROM bbt_keys k CROSS JOIN items i ON i.key = k.item_key
     WHERE k.key = ?1 COLLATE NOCASE AND k.item_key <> ?2 AND i.deleted = 0
     AND i.library_id = COALESCE((SELECT library_id FROM items WHERE key = ?2), 1)";

fn taken(db: &dyn SqlBackend, candidate: &str, self_key: &str, s: &BbtSettings) -> CoreResult<bool> {
    let rows = db.query_rows(
        TAKEN_SQL,
        &[
            SqlValue::Text(candidate.to_owned()),
            SqlValue::Text(self_key.to_owned()),
        ],
    )?;
    if s.key_case_insensitive {
        Ok(!rows.is_empty())
    } else {
        Ok(rows.iter().any(|r| r.get_str("key") == Some(candidate)))
    }
}

fn disambiguate(
    db: &dyn SqlBackend,
    self_key: &str,
    text: &str,
    offset: usize,
    template: &str,
    s: &BbtSettings,
    fallback: &str,
) -> CoreResult<String> {
    let plain_check = text.replace(MARK, "");
    if plain_check.is_empty() {
        for i in -1..100_000i32 {
            let c = if i < 0 {
                fallback.to_owned()
            } else {
                format!("{fallback}{}", format_postfix("%(a)s", f64::from(i)))
            };
            if !taken(db, &c, self_key, s)? {
                return Ok(c);
            }
        }
        return Ok(fallback.to_owned());
    }
    let mut i: i32 = if offset > 0 { offset as i32 - 1 } else { -1 };
    for _ in 0..100_000 {
        let post = if i < 0 {
            String::new()
        } else {
            format_postfix(template, f64::from(i))
        };
        let candidate = text.replace(MARK, &post);
        if !taken(db, &candidate, self_key, s)? {
            return Ok(candidate);
        }
        i += 1;
    }
    Ok(text.replace(MARK, &format!("-{self_key}")))
}

fn fold_citekey(candidate: &str, case_insensitive: bool) -> String {
    if case_insensitive {
        candidate.to_lowercase()
    } else {
        candidate.to_owned()
    }
}

fn disambiguate_in_memory(
    taken_keys: &HashSet<String>,
    self_key: &str,
    text: &str,
    offset: usize,
    template: &str,
    case_insensitive: bool,
    fallback: &str,
) -> String {
    let plain_check = text.replace(MARK, "");
    if plain_check.is_empty() {
        for i in -1..100_000i32 {
            let c = if i < 0 {
                fallback.to_owned()
            } else {
                format!("{fallback}{}", format_postfix("%(a)s", f64::from(i)))
            };
            if !taken_keys.contains(&fold_citekey(&c, case_insensitive)) {
                return c;
            }
        }
        return fallback.to_owned();
    }
    let mut i: i32 = if offset > 0 { offset as i32 - 1 } else { -1 };
    for _ in 0..100_000 {
        let post = if i < 0 {
            String::new()
        } else {
            format_postfix(template, f64::from(i))
        };
        let candidate = text.replace(MARK, &post);
        if !taken_keys.contains(&fold_citekey(&candidate, case_insensitive)) {
            return candidate;
        }
        i += 1;
    }
    text.replace(MARK, &format!("-{self_key}"))
}

fn upsert_key_row(
    db: &dyn SqlBackend,
    item: &str,
    key: &str,
    pinned: bool,
    formula: &str,
    hash: &str,
) -> CoreResult<()> {
    db.execute(
        "INSERT INTO bbt_keys(item_key, key, pinned, formula, data_hash, updated)
         VALUES(?1, ?2, ?3, ?4, ?5, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
         ON CONFLICT(item_key) DO UPDATE SET key = excluded.key, pinned = excluded.pinned,
           formula = excluded.formula, data_hash = excluded.data_hash, updated = excluded.updated",
        &[
            SqlValue::Text(item.to_owned()),
            SqlValue::Text(key.to_owned()),
            SqlValue::Integer(i64::from(pinned)),
            SqlValue::Text(formula.to_owned()),
            SqlValue::Text(hash.to_owned()),
        ],
    )?;
    Ok(())
}

fn sync_one(
    db: &dyn SqlBackend,
    item_key: &str,
    s: &BbtSettings,
    fv: &str,
    compiled: Option<&Compiled>,
    cfg: &FormulaConfig,
    force: bool,
) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT key, item_type, parent_key, deleted, data FROM items WHERE key = ?",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let Some(row) = rows.first() else {
        db.execute(
            "DELETE FROM bbt_keys WHERE item_key = ?",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        return Ok(true);
    };
    let it = row.get_str("item_type").unwrap_or("");
    if row.get_str("parent_key").is_some_and(|p| !p.is_empty())
        || matches!(it, "note" | "attachment" | "annotation")
    {
        db.execute(
            "DELETE FROM bbt_keys WHERE item_key = ?",
            &[SqlValue::Text(item_key.to_owned())],
        )?;
        return Ok(true);
    }
    let data_val: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
    let data_map = data_val.as_object().cloned().unwrap_or_default();
    let hash = data_hash(&data_map);
    let pin = pinned_key_of(&data_val);
    if !pin.is_empty() {
        upsert_key_row(db, item_key, &pin, true, "", &hash)?;
        // A generated key that is now taken by this pin has to be made again.
        let holders = db.query_rows(
            "SELECT k.item_key, k.key FROM bbt_keys k CROSS JOIN items i ON i.key = k.item_key
             WHERE k.key = ?1 COLLATE NOCASE AND k.item_key <> ?2 AND k.pinned = 0 AND i.deleted = 0
             AND i.library_id = (SELECT library_id FROM items WHERE key = ?2)",
            &[
                SqlValue::Text(pin.clone()),
                SqlValue::Text(item_key.to_owned()),
            ],
        )?;
        for holder in &holders {
            let collides = s.key_case_insensitive || holder.get_str("key") == Some(pin.as_str());
            if collides && let Some(holder) = holder.get_str("item_key") {
                // `false` only means the formula cannot run; the old key then stays.
                sync_one(db, holder, s, fv, compiled, cfg, false)?;
            }
        }
        return Ok(true);
    }
    let cur_rows = db.query_rows(
        "SELECT key, pinned, formula, data_hash FROM bbt_keys WHERE item_key = ?",
        &[SqlValue::Text(item_key.to_owned())],
    )?;
    let deleted = row.get_i64("deleted").unwrap_or(0);
    if let Some(cur) = cur_rows.first() {
        let cur_pinned = cur.get_i64("pinned").unwrap_or(0) != 0;
        let cur_hash = cur.get_str("data_hash").unwrap_or("");
        let cur_formula = cur.get_str("formula").unwrap_or("");
        let cur_key = cur.get_str("key").unwrap_or("");
        if !cur_pinned
            && !force
            && cur_hash == hash
            && cur_formula == fv
            && !(deleted == 0 && taken(db, cur_key, item_key, s)?)
        {
            return Ok(true);
        }
    }
    let Some(compiled) = compiled else {
        return Ok(false);
    };
    let Ok(generated) = generate(compiled, &data_val, cfg) else {
        return Ok(false);
    };
    let tmpl = if valid_postfix(&generated.postfix.template) {
        generated.postfix.template.as_str()
    } else {
        "%(a)s"
    };
    let key = disambiguate(
        db,
        item_key,
        &generated.text,
        generated.postfix.offset.max(0) as usize,
        tmpl,
        s,
        &item_key.to_lowercase(),
    )?;
    upsert_key_row(db, item_key, &key, false, fv, &hash)?;
    Ok(true)
}

/// Items whose keys are made in one transaction: other writers (a save from the browser) get their
/// turn between two chunks of a large import.
const FLUSH_CHUNK: usize = 200;

pub fn flush_dirty(db: &dyn SqlBackend) -> CoreResult<usize> {
    flush_dirty_with_progress(db, |_, _| {})
}

/// [`flush_dirty`] that calls `on_progress(done, total)` before the first chunk and after each
/// one, outside its transaction. `done` stays below `total` when the formula cannot run.
pub fn flush_dirty_with_progress<F>(db: &dyn SqlBackend, mut on_progress: F) -> CoreResult<usize>
where
    F: FnMut(usize, usize),
{
    if cannot_write(db) {
        return Ok(0);
    }
    let dirty = db.query_rows(
        "SELECT d.item_key FROM bbt_dirty d LEFT JOIN items i ON i.key = d.item_key ORDER BY i.date_added, i.rowid, d.item_key",
        &[],
    )?;
    if dirty.is_empty() {
        return Ok(0);
    }
    let s = get_bbt_settings(db)?;
    let fv = formula_version(&s);
    let compiled = compile(&s.citekey_format).ok();
    let cfg = formula_config_from_settings(&s);
    let mut n = 0usize;
    on_progress(0, dirty.len());
    for chunk in dirty.chunks(FLUSH_CHUNK) {
        let formula_runs = in_tx(db, || {
            for r in chunk {
                let Some(ik) = r.get_str("item_key") else {
                    continue;
                };
                if !sync_one(db, ik, &s, &fv, compiled.as_ref(), &cfg, false)? {
                    return Ok(false);
                }
                db.execute(
                    "DELETE FROM bbt_dirty WHERE item_key = ?",
                    &[SqlValue::Text(ik.to_owned())],
                )?;
                n += 1;
            }
            Ok(true)
        })?;
        on_progress(n, dirty.len());
        if !formula_runs {
            break;
        }
    }
    Ok(n)
}

pub fn ensure_keys(db: &dyn SqlBackend, item_keys: &[String]) -> CoreResult<()> {
    flush_dirty(db)?;
    if item_keys.is_empty() {
        return Ok(());
    }
    let keys_json = serde_json::to_string(item_keys)?;
    let have_rows = db.query_rows(
        "SELECT item_key FROM bbt_keys WHERE item_key IN (SELECT value FROM json_each(?))",
        &[SqlValue::Text(keys_json)],
    )?;
    let have: HashSet<String> = have_rows
        .into_iter()
        .filter_map(|r| r.get_str("item_key").map(str::to_owned))
        .collect();
    let missing: Vec<&String> = item_keys.iter().filter(|k| !have.contains(*k)).collect();
    if missing.is_empty() || cannot_write(db) {
        return Ok(());
    }
    let s = get_bbt_settings(db)?;
    let fv = formula_version(&s);
    let compiled = compile(&s.citekey_format).ok();
    let cfg = formula_config_from_settings(&s);
    in_tx(db, || {
        for k in missing {
            let _ = sync_one(db, k, &s, &fv, compiled.as_ref(), &cfg, false)?;
        }
        Ok(())
    })?;
    Ok(())
}

pub fn get_key_infos(
    db: &dyn SqlBackend,
    item_keys: &[String],
) -> CoreResult<HashMap<String, Option<KeyInfo>>> {
    ensure_keys(db, item_keys)?;
    let mut out: HashMap<String, Option<KeyInfo>> =
        item_keys.iter().map(|k| (k.clone(), None)).collect();
    if item_keys.is_empty() {
        return Ok(out);
    }
    let keys_json = serde_json::to_string(item_keys)?;
    let rows = db.query_rows(
        "SELECT item_key, key, pinned FROM bbt_keys WHERE item_key IN (SELECT value FROM json_each(?))",
        &[SqlValue::Text(keys_json)],
    )?;
    for r in rows {
        if let (Some(ik), Some(k)) = (r.get_str("item_key"), r.get_str("key")) {
            out.insert(
                ik.to_owned(),
                Some(KeyInfo {
                    key: k.to_owned(),
                    pinned: r.get_i64("pinned").unwrap_or(0) != 0,
                }),
            );
        }
    }
    Ok(out)
}

/// Give every item object that has a `key` but no `citationKey` the key stored for it, so cite
/// tools use the same keys as the app and the exports. One lookup for the whole slice.
pub fn fill_stored_citation_keys(db: &dyn SqlBackend, items: &mut [Value]) -> CoreResult<()> {
    let has_key = |item: &Value| {
        item.get("citationKey")
            .and_then(Value::as_str)
            .is_some_and(|k| !k.trim().is_empty())
    };
    let wanted: Vec<String> = items
        .iter()
        .filter(|item| !has_key(item))
        .filter_map(|item| item.get("key").and_then(Value::as_str).map(str::to_owned))
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let infos = get_key_infos(db, &wanted)?;
    for item in items {
        if has_key(item) {
            continue;
        }
        let Some(info) = item
            .get("key")
            .and_then(Value::as_str)
            .and_then(|k| infos.get(k))
            .and_then(Option::as_ref)
        else {
            continue;
        };
        if let Some(obj) = item.as_object_mut() {
            obj.insert("citationKey".to_owned(), Value::String(info.key.clone()));
        }
    }
    Ok(())
}

pub fn items_for_citekey(
    db: &dyn SqlBackend,
    citekey: &str,
    library_id: i64,
) -> CoreResult<Vec<String>> {
    flush_dirty(db)?;
    let rows = db.query_rows(
        "SELECT k.item_key FROM bbt_keys k CROSS JOIN items i ON i.key = k.item_key
         WHERE k.key = ? COLLATE NOCASE AND i.deleted = 0 AND i.library_id = ?
         ORDER BY k.pinned DESC, i.date_added",
        &[
            SqlValue::Text(citekey.to_owned()),
            SqlValue::Integer(library_id),
        ],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.get_str("item_key").map(str::to_owned))
        .collect())
}

pub fn refresh_keys(db: &dyn SqlBackend, item_keys: Option<&[String]>) -> CoreResult<usize> {
    refresh_keys_with_progress(db, item_keys, |_, _| {})
}

pub fn refresh_keys_with_progress<F>(
    db: &dyn SqlBackend,
    item_keys: Option<&[String]>,
    mut on_progress: F,
) -> CoreResult<usize>
where
    F: FnMut(usize, usize),
{
    const PROGRESS_STRIDE: usize = 200;

    if let Some(ik) = item_keys {
        flush_dirty(db)?;
        let s = get_bbt_settings(db)?;
        let fv = formula_version(&s);
        let compiled = compile(&s.citekey_format).ok();
        let cfg = formula_config_from_settings(&s);
        let mut n = 0usize;
        in_tx(db, || {
            let j = serde_json::to_string(ik)?;
            db.execute(
                "DELETE FROM bbt_keys WHERE pinned = 0 AND item_key IN (SELECT value FROM json_each(?))",
                &[SqlValue::Text(j.clone())],
            )?;
            let keys: Vec<String> = db
                .query_rows(
                    "SELECT key FROM items WHERE key IN (SELECT value FROM json_each(?)) ORDER BY date_added, rowid",
                    &[SqlValue::Text(j)],
                )?
                .into_iter()
                .filter_map(|r| r.get_str("key").map(str::to_owned))
                .collect();
            let total = keys.len();
            on_progress(0, total);
            for k in keys {
                let _ = sync_one(db, &k, &s, &fv, compiled.as_ref(), &cfg, true)?;
                n += 1;
                if n < total && n % PROGRESS_STRIDE == 0 {
                    on_progress(n, total);
                }
            }
            on_progress(total, total);
            Ok(())
        })?;
        return Ok(n);
    }

    // Bulk refresh path: compile formula once, disambiguate in memory with O(1) HashSet lookups
    // per library, and perform the DB writes inside one atomic transaction with the per-row
    // quick_search FTS5 triggers temporarily dropped and rebuilt once at the end.
    let s = get_bbt_settings(db)?;
    let fv = formula_version(&s);
    let compiled = compile(&s.citekey_format).ok();
    let cfg = formula_config_from_settings(&s);

    let rows = db.query_rows(
        "SELECT key, library_id, deleted, data FROM items
         WHERE parent_key IS NULL AND item_type NOT IN ('note','attachment','annotation')
         ORDER BY date_added, rowid",
        &[],
    )?;
    let total = rows.len();
    on_progress(0, total);

    struct ParsedCandidate {
        item_key: String,
        library_id: i64,
        deleted: bool,
        data_val: Value,
        hash: String,
        pin: String,
    }
    struct PlannedKey {
        item_key: String,
        key: String,
        pinned: bool,
        formula: String,
        hash: String,
    }

    let mut candidates = Vec::with_capacity(total);
    let mut taken_by_lib: HashMap<i64, HashSet<String>> = HashMap::new();
    for r in rows {
        let Some(item_key) = r.get_str("key").map(str::to_owned) else {
            continue;
        };
        let library_id = r.get_i64("library_id").unwrap_or(USER_LIBRARY);
        let deleted = r.get_i64("deleted").unwrap_or(0) != 0;
        let data_val: Value = serde_json::from_str(r.get_str("data").unwrap_or("{}"))?;
        let hash = match data_val.as_object() {
            Some(map) => data_hash(map),
            None => data_hash(&Map::new()),
        };
        let pin = pinned_key_of(&data_val);
        if !pin.is_empty() && !deleted {
            taken_by_lib
                .entry(library_id)
                .or_default()
                .insert(fold_citekey(&pin, s.key_case_insensitive));
        }
        candidates.push(ParsedCandidate {
            item_key,
            library_id,
            deleted,
            data_val,
            hash,
            pin,
        });
    }

    let mut planned = Vec::with_capacity(candidates.len());
    let mut visited = 0usize;
    for cand in candidates {
        if !cand.pin.is_empty() {
            planned.push(PlannedKey {
                item_key: cand.item_key,
                key: cand.pin,
                pinned: true,
                formula: String::new(),
                hash: cand.hash,
            });
        } else if let Some(ref compiled_formula) = compiled
            && let Ok(generated) = generate(compiled_formula, &cand.data_val, &cfg)
        {
            let tmpl = if valid_postfix(&generated.postfix.template) {
                generated.postfix.template.as_str()
            } else {
                "%(a)s"
            };
            let lib_taken = taken_by_lib.entry(cand.library_id).or_default();
            let fallback = cand.item_key.to_lowercase();
            let key = disambiguate_in_memory(
                lib_taken,
                &cand.item_key,
                &generated.text,
                generated.postfix.offset.max(0) as usize,
                tmpl,
                s.key_case_insensitive,
                &fallback,
            );
            if !cand.deleted {
                lib_taken.insert(fold_citekey(&key, s.key_case_insensitive));
            }
            planned.push(PlannedKey {
                item_key: cand.item_key,
                key,
                pinned: false,
                formula: fv.clone(),
                hash: cand.hash,
            });
        }
        visited += 1;
        if visited < total && visited % PROGRESS_STRIDE == 0 {
            on_progress(visited, total);
        }
    }

    in_tx(db, || {
        // SQLite DDL is transactional, so any error inside `in_tx` rolls back DROP TRIGGER too.
        let bbt_triggers: Vec<(String, String)> = db
            .query_rows(
                "SELECT name, sql FROM sqlite_master
                 WHERE type = 'trigger'
                   AND name IN ('quick_search_bbt_ai', 'quick_search_bbt_au', 'quick_search_bbt_ad')
                   AND sql IS NOT NULL",
                &[],
            )?
            .into_iter()
            .filter_map(|r| Some((r.get_str("name")?.to_owned(), r.get_str("sql")?.to_owned())))
            .collect();

        for (name, _) in &bbt_triggers {
            db.execute(&format!("DROP TRIGGER IF EXISTS {name}"), &[])?;
        }

        db.execute("DELETE FROM bbt_keys WHERE pinned = 0", &[])?;
        db.execute(
            "DELETE FROM bbt_keys WHERE item_key NOT IN (
                SELECT key FROM items
                WHERE parent_key IS NULL AND item_type NOT IN ('note','attachment','annotation')
             )",
            &[],
        )?;
        db.execute("DELETE FROM bbt_dirty", &[])?;

        for row in &planned {
            upsert_key_row(
                db,
                &row.item_key,
                &row.key,
                row.pinned,
                &row.formula,
                &row.hash,
            )?;
        }

        if !bbt_triggers.is_empty() {
            rebuild_quick_index(db)?;
            for (_, sql) in &bbt_triggers {
                db.execute_batch(sql)?;
            }
        }
        Ok(())
    })?;

    on_progress(total, total);
    Ok(visited)
}

// -----------------------------------------------------------------------------
// Gather items & exportBetterFormat (export/index.ts + io/export.ts)
// -----------------------------------------------------------------------------

fn collection_subtree_keys(db: &dyn SqlBackend, root: &str) -> CoreResult<Vec<String>> {
    let rows = db.query_rows(
        "WITH RECURSIVE c(key) AS (
            SELECT key FROM collections WHERE key = ?1
            UNION SELECT k.key FROM collections k JOIN c ON k.parent_key = c.key
         ) SELECT key FROM c",
        &[SqlValue::Text(root.to_owned())],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect())
}

pub fn gather_bbt_items(
    db: &dyn SqlBackend,
    scope_keys: Option<&[String]>,
    collection_key: Option<&str>,
    include_notes: bool,
    base_dir: Option<&str>,
) -> CoreResult<Vec<BbtExportItem>> {
    let keys: Vec<String> = if let Some(req_keys) = scope_keys {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for k in req_keys {
            if !seen.insert(k.clone()) {
                continue;
            }
            let rows = db.query_rows(
                "SELECT key, parent_key FROM items WHERE key = ? AND item_type NOT IN ('note','attachment','annotation')",
                &[SqlValue::Text(k.clone())],
            )?;
            if let Some(r) = rows.first()
                && r.get_str("parent_key").is_none_or(str::is_empty)
            {
                out.push(k.clone());
            }
        }
        out
    } else if let Some(ck) = collection_key {
        let sub = collection_subtree_keys(db, ck)?;
        if sub.is_empty() {
            return Err(CoreError::http(404, "collection not found"));
        }
        let sub_json = serde_json::to_string(&sub)?;
        db.query_rows(
            "SELECT DISTINCT i.key, i.date_added FROM collection_items ci JOIN items i ON i.key = ci.item_key
             WHERE ci.collection_key IN (SELECT value FROM json_each(?)) AND i.deleted = 0 AND i.parent_key IS NULL
               AND i.item_type NOT IN ('note','attachment','annotation')
             ORDER BY i.date_added, i.key",
            &[SqlValue::Text(sub_json)],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect()
    } else {
        db.query_rows(
            "SELECT key FROM items WHERE deleted = 0 AND parent_key IS NULL AND library_id = ?
               AND item_type NOT IN ('note','attachment','annotation')
             ORDER BY date_added, key",
            &[SqlValue::Integer(USER_LIBRARY)],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect()
    };

    let keys_json = serde_json::to_string(&keys)?;
    let mut tags_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for r in db.query_rows(
        "SELECT item_key, tag FROM item_tags WHERE item_key IN (SELECT value FROM json_each(?)) ORDER BY item_key, tag COLLATE NOCASE",
        &[SqlValue::Text(keys_json.clone())],
    )? {
        if let (Some(ik), Some(t)) = (r.get_str("item_key"), r.get_str("tag")) {
            tags_by_item.entry(ik.to_owned()).or_default().push(t.to_owned());
        }
    }

    let mut files_by_item: HashMap<String, Vec<String>> = HashMap::new();
    for r in db.query_rows(
        "SELECT i.parent_key AS parent_key, a.link_mode, a.path
         FROM attachments a JOIN items i ON i.key = a.item_key
         WHERE i.parent_key IN (SELECT value FROM json_each(?)) AND i.deleted = 0
         ORDER BY i.parent_key, i.date_added, i.key",
        &[SqlValue::Text(keys_json)],
    )? {
        if let (Some(pk), Some(raw_path)) = (r.get_str("parent_key"), r.get_str("path"))
            && r.get_str("link_mode") != Some("linked_url")
        {
            let resolved = resolve_stored_path_with_base(Some(raw_path), base_dir)
                .unwrap_or_else(|| raw_path.to_owned());
            files_by_item.entry(pk.to_owned()).or_default().push(resolved);
        }
    }

    let mut out = Vec::with_capacity(keys.len());
    for key in keys {
        let rows = db.query_rows(
            "SELECT data FROM items WHERE key = ?",
            &[SqlValue::Text(key.clone())],
        )?;
        let Some(row) = rows.first() else {
            continue;
        };
        let data: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
        let note_html = if include_notes {
            let notes: Vec<String> = db
                .query_rows(
                    "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note' AND deleted = 0 ORDER BY date_added, key",
                    &[SqlValue::Text(key.clone())],
                )?
                .into_iter()
                .filter_map(|nr| {
                    let nv: Value = serde_json::from_str(nr.get_str("data")?).ok()?;
                    nv.get("note")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .collect();
            Some(notes)
        } else {
            None
        };
        out.push(BbtExportItem {
            data,
            tags: tags_by_item.remove(&key).unwrap_or_default(),
            note_html,
            files: files_by_item.remove(&key),
        });
    }
    Ok(out)
}

pub fn export_better_format(
    db: &dyn SqlBackend,
    format: BbtExportFormat,
    items: &[BbtExportItem],
    opts: &BibOptions,
) -> CoreResult<String> {
    let st = get_bbt_settings(db)?;
    let item_keys: Vec<String> = items
        .iter()
        .filter_map(|i| i.data.get("key").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let infos = get_key_infos(db, &item_keys)?;
    let keys: Vec<String> = items
        .iter()
        .map(|i| {
            let ik = i.data.get("key").and_then(Value::as_str).unwrap_or("");
            infos
                .get(ik)
                .and_then(|o| o.as_ref())
                .map(|ki| ki.key.clone())
                .unwrap_or_else(|| ik.to_owned())
        })
        .collect();
    Ok(match format {
        BbtExportFormat::BetterBibtex => {
            export_better_bib(items, &keys, TexFlavor::Bibtex, &st, opts)
        }
        BbtExportFormat::BetterBiblatex => {
            export_better_bib(items, &keys, TexFlavor::Biblatex, &st, opts)
        }
        BbtExportFormat::BetterCslJson => export_better_csl_json(items, &keys),
        BbtExportFormat::BetterCslYaml => export_better_csl_yaml(items, &keys),
    })
}

// -----------------------------------------------------------------------------
// CAYW formatting (bbt/cite.ts)
// -----------------------------------------------------------------------------

fn label_abbr(label: &str) -> &str {
    match label {
        "article" => "art.",
        "chapter" => "ch.",
        "subchapter" => "subch.",
        "column" => "col.",
        "figure" => "fig.",
        "line" => "l.",
        "note" => "n.",
        "issue" => "no.",
        "opus" => "op.",
        "page" => "p.",
        "paragraph" => "para.",
        "subparagraph" => "subpara.",
        "part" => "pt.",
        "rule" => "r.",
        "section" => "sec.",
        "subsection" => "subsec.",
        "Section" => "Sec.",
        "sub verbo" => "sv.",
        "schedule" => "sch.",
        "title" => "tit.",
        "verse" => "vrs.",
        "volume" => "vol.",
        other => other,
    }
}

fn locator_text(p: &Pick, params: &BTreeMap<String, String>) -> String {
    let Some(loc) = p.locator.as_deref().filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let label = p.label.as_deref().filter(|s| !s.is_empty()).unwrap_or("page");
    let abbr = params
        .get(label)
        .map(String::as_str)
        .unwrap_or_else(|| label_abbr(label));
    if abbr.is_empty() {
        loc.to_owned()
    } else {
        format!("{abbr} {loc}")
    }
}

fn post_text(p: &Pick, params: &BTreeMap<String, String>) -> String {
    let lt = locator_text(p, params);
    let suf = p.suffix.as_deref().unwrap_or("");
    match (lt.is_empty(), suf.is_empty()) {
        (true, true) => String::new(),
        (false, true) => lt,
        (true, false) => suf.to_owned(),
        (false, false) => format!("{lt} {suf}"),
    }
}

fn is_plain_pick(p: &Pick) -> bool {
    p.prefix.as_deref().is_none_or(str::is_empty)
        && p.suffix.as_deref().is_none_or(str::is_empty)
        && p.locator.as_deref().is_none_or(str::is_empty)
}

fn unique_preserve(keys: &[&str]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &k in keys {
        if seen.insert(k) {
            out.push(k.to_owned());
        }
    }
    out
}

pub fn format_picks(picks: &[Pick], params: &BTreeMap<String, String>) -> CoreResult<String> {
    let format = params
        .get("format")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("cite")
        .to_ascii_lowercase();
    let keys: Vec<&str> = picks.iter().map(|p| p.citation_key.as_str()).collect();
    match format.as_str() {
        "key" => Ok(unique_preserve(&keys).join(",")),
        "cite" | "latex" | "natbib" | "citep" | "citet" => {
            let base = if format == "citep" || format == "citet" {
                format.as_str()
            } else {
                params
                    .get("command")
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("cite")
            };
            let no_author = picks.iter().filter(|p| p.suppress_author == Some(true)).count();
            if picks.iter().all(is_plain_pick) && (no_author == 0 || no_author == picks.len()) {
                let cmd = if no_author > 0 { "citeyear" } else { base };
                return Ok(format!("\\{cmd}{{{}}}", unique_preserve(&keys).join(",")));
            }
            let out: String = picks
                .iter()
                .map(|p| {
                    let post = post_text(p, params);
                    let pre = p.prefix.as_deref().unwrap_or("");
                    let opts = if !pre.is_empty() || !post.is_empty() {
                        if !pre.is_empty() {
                            format!("[{pre}][{post}]")
                        } else {
                            format!("[{post}]")
                        }
                    } else {
                        String::new()
                    };
                    let cmd = if p.suppress_author == Some(true) {
                        "citeyear"
                    } else {
                        base
                    };
                    format!("\\{cmd}{opts}{{{}}}", p.citation_key)
                })
                .collect();
            Ok(out)
        }
        "biblatex" => {
            let cmd = params
                .get("command")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("autocite");
            let extras = picks.iter().any(|p| !is_plain_pick(p));
            let no_author = picks.iter().any(|p| p.suppress_author == Some(true));
            if !extras {
                if no_author
                    && picks.len() == 1
                    && matches!(cmd, "cite" | "autocite" | "parencite")
                {
                    return Ok(format!("\\{cmd}*{{{}}}", keys[0]));
                }
                return Ok(format!("\\{cmd}{{{}}}", unique_preserve(&keys).join(",")));
            }
            let one = |p: &Pick| -> String {
                let post = post_text(p, params);
                let pre = p.prefix.as_deref().unwrap_or("");
                let opts = if !pre.is_empty() || !post.is_empty() {
                    format!("[{pre}][{post}]")
                } else {
                    String::new()
                };
                format!("{opts}{{{}}}", p.citation_key)
            };
            if picks.len() == 1 {
                Ok(format!("\\{cmd}{}", one(&picks[0])))
            } else {
                let joined: String = picks.iter().map(one).collect();
                Ok(format!("\\{cmd}s{joined}"))
            }
        }
        "mmd" => Ok(picks
            .iter()
            .map(|p| {
                let lt = locator_text(p, params);
                if lt.is_empty() {
                    format!("[#{}][]", p.citation_key)
                } else {
                    format!("[{lt}][#{}][]", p.citation_key)
                }
            })
            .collect()),
        "pandoc" => {
            let parts: Vec<String> = picks
                .iter()
                .map(|p| {
                    let post = post_text(p, params);
                    let pre = p
                        .prefix
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(|s| format!("{s} "))
                        .unwrap_or_default();
                    let minus = if p.suppress_author == Some(true) {
                        "-"
                    } else {
                        ""
                    };
                    let suf = if post.is_empty() {
                        String::new()
                    } else {
                        format!(", {post}")
                    };
                    format!("{pre}{minus}@{}{suf}", p.citation_key)
                })
                .collect();
            let text = parts.join("; ");
            if params.get("brackets").is_some_and(|b| !b.is_empty()) {
                Ok(format!("[{text}]"))
            } else {
                Ok(text)
            }
        }
        "textcite" => Ok(picks
            .iter()
            .map(|p| format!("@{}", p.citation_key))
            .collect::<Vec<_>>()
            .join(", ")),
        "asciidoctor-bibtex" => {
            let inner: Vec<String> = picks
                .iter()
                .map(|p| {
                    if p.locator.as_deref().is_some_and(|s| !s.is_empty()) {
                        format!("{}({})", p.citation_key, locator_text(p, params))
                    } else {
                        p.citation_key.clone()
                    }
                })
                .collect();
            Ok(format!("cite:[{}]", inner.join(", ")))
        }
        "typst" => Ok(picks
            .iter()
            .map(|p| {
                if p.locator.as_deref().is_some_and(|s| !s.is_empty()) {
                    format!("@{}[{}]", p.citation_key, locator_text(p, params))
                } else {
                    format!("@{}", p.citation_key)
                }
            })
            .collect::<Vec<_>>()
            .join(" ")),
        "org-mode" => Ok(format!(
            "[cite:{}]",
            picks
                .iter()
                .map(|p| format!("@{}", p.citation_key))
                .collect::<Vec<_>>()
                .join(";")
        )),
        "jupyter" => Ok(format!(
            "<cite data-cite=\"{}\"></cite>",
            unique_preserve(&keys).join(", ")
        )),
        _ => Err(CoreError::http(
            400,
            format!("unsupported CAYW format \"{format}\""),
        )),
    }
}

fn first_four_digits(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    let i = b.windows(4).position(|w| w.iter().all(u8::is_ascii_digit))?;
    Some(&s[i..i + 4])
}

#[cfg(test)]
mod first_four_digits_tests {
    use super::first_four_digits;

    #[test]
    fn short_strings_do_not_panic() {
        assert_eq!(first_four_digits(""), None);
        assert_eq!(first_four_digits("99"), None);
        assert_eq!(first_four_digits("x1999y"), Some("1999"));
    }
}

pub fn scannable_cites(
    db: &dyn SqlBackend,
    picks: &[Pick],
    params: &BTreeMap<String, String>,
) -> CoreResult<String> {
    let mut out = String::new();
    for p in picks {
        let rows = db.query_rows(
            "SELECT data FROM items WHERE key = ?",
            &[SqlValue::Text(p.item_key.clone())],
        )?;
        let data: Option<Value> = rows
            .first()
            .and_then(|r| r.get_str("data"))
            .and_then(|s| serde_json::from_str(s).ok());
        let authors: Vec<String> = data
            .as_ref()
            .and_then(|d| d.get("creators"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
                    .filter_map(|c| {
                        c.get("lastName")
                            .or_else(|| c.get("name"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let date_str = data
            .as_ref()
            .and_then(|d| d.get("date"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let year = first_four_digits(date_str).unwrap_or("");
        let authors_joined = authors.join(", ");
        let short = match (authors_joined.is_empty(), year.is_empty()) {
            (true, true) => String::new(),
            (false, true) => authors_joined,
            (true, false) => year.to_owned(),
            (false, false) => format!("{authors_joined}, {year}"),
        };
        let mid = if p.suppress_author == Some(true) {
            format!("-{short}")
        } else {
            short
        };
        out.push_str(&format!(
            "{{ {} | {} | {} | {} | zotero://select/library/items/{} }}",
            p.prefix.as_deref().unwrap_or(""),
            mid,
            locator_text(p, params),
            p.suffix.as_deref().unwrap_or(""),
            p.item_key
        ));
    }
    Ok(out)
}

pub fn translator_format(name: &str) -> Option<BbtExportFormat> {
    let compact: String = name
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .collect();
    if let Some(f) = BbtExportFormat::from_str_name(&compact) {
        return Some(f);
    }
    let stripped = compact.strip_prefix("better").unwrap_or(&compact);
    match stripped {
        "bib" | "biblatex" => Some(BbtExportFormat::BetterBiblatex),
        "bibtex" => Some(BbtExportFormat::BetterBibtex),
        "json" | "csljson" => Some(BbtExportFormat::BetterCslJson),
        "yaml" | "yml" | "cslyaml" => Some(BbtExportFormat::BetterCslYaml),
        _ => None,
    }
}

pub fn cayw_output(
    db: &dyn SqlBackend,
    picks: &[Pick],
    params: &BTreeMap<String, String>,
    host: &mut dyn BbtHost,
) -> CoreResult<(String, &'static str)> {
    let format = params
        .get("format")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("cite")
        .to_ascii_lowercase();
    match format.as_str() {
        "json" => {
            let mut arr = Vec::with_capacity(picks.len());
            for p in picks {
                let item_data: Value = db
                    .query_rows(
                        "SELECT data FROM items WHERE key = ?",
                        &[SqlValue::Text(p.item_key.clone())],
                    )?
                    .first()
                    .and_then(|r| r.get_str("data"))
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or(Value::Null);
                arr.push(json!({
                    "citationKey": p.citation_key,
                    "itemKey": p.item_key,
                    "id": format!("http://zotero.org/users/local/items/{}", p.item_key),
                    "locator": p.locator.as_deref().unwrap_or(""),
                    "label": p.label.as_deref().unwrap_or("page"),
                    "prefix": p.prefix.as_deref().unwrap_or(""),
                    "suffix": p.suffix.as_deref().unwrap_or(""),
                    "suppressAuthor": p.suppress_author == Some(true),
                    "itemData": item_data,
                }));
            }
            Ok((
                serde_json::to_string(&arr)?,
                "application/json; charset=utf-8",
            ))
        }
        "scannable-cite" => Ok((
            scannable_cites(db, picks, params)?,
            "text/plain; charset=utf-8",
        )),
        "formatted-citation" | "formatted-bibliography" => {
            let mode = if format == "formatted-citation" {
                "citation"
            } else {
                "bibliography"
            };
            let keys: Vec<String> = picks.iter().map(|p| p.item_key.clone()).collect();
            let style = params.get("style").map(String::as_str).filter(|s| !s.is_empty());
            let locale = params.get("locale").map(String::as_str).filter(|s| !s.is_empty());
            let out = host.format_cite(db, &keys, style, locale, mode, "text")?;
            Ok((out, "text/plain; charset=utf-8"))
        }
        "translate" => {
            let raw_t = params
                .get("translator")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("biblatex");
            let tr = translator_format(raw_t)
                .ok_or_else(|| CoreError::http(400, format!("unknown translator {raw_t}")))?;
            let include_notes = params.get("exportNotes").map(String::as_str) == Some("true");
            let keys: Vec<String> = picks.iter().map(|p| p.item_key.clone()).collect();
            let items = gather_bbt_items(
                db,
                Some(&keys),
                None,
                include_notes,
                host.base_dir().as_deref(),
            )?;
            let out = export_better_format(
                db,
                tr,
                &items,
                &BibOptions {
                    include_notes: Some(include_notes),
                    ..Default::default()
                },
            )?;
            Ok((out, "text/plain; charset=utf-8"))
        }
        "eta" => Err(CoreError::http(
            400,
            "the eta CAYW format is not supported by Zinc (use json and format it yourself)",
        )),
        _ => Ok((format_picks(picks, params)?, "text/plain; charset=utf-8")),
    }
}

// -----------------------------------------------------------------------------
// Collection paths & RPC implementation (rpc.ts)
// -----------------------------------------------------------------------------

fn path_segments(path: &str) -> Vec<String> {
    if let Some(rest) = path.strip_prefix("//") {
        return rest
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
    }
    let mut parts: Vec<String> = path
        .split('/')
        .enumerate()
        .filter(|(i, p)| !(*i == 0 && p.is_empty()))
        .map(|(_, p)| p.to_owned())
        .collect();
    if let Some(first) = parts.first()
        && (first.is_empty() || first.eq_ignore_ascii_case(LIBRARY_NAME))
    {
        parts.remove(0);
    }
    parts.into_iter().filter(|s| !s.is_empty()).collect()
}

pub fn resolve_collection_path(
    db: &dyn SqlBackend,
    path: &str,
    create: bool,
) -> CoreResult<Option<String>> {
    let mut parent: Option<String> = None;
    for name in path_segments(path) {
        let rows = db.query_rows(
            "SELECT key FROM collections WHERE name = ? AND parent_key IS ?",
            &[
                SqlValue::Text(name.clone()),
                parent
                    .as_ref()
                    .map(|p| SqlValue::Text(p.clone()))
                    .unwrap_or(SqlValue::Null),
            ],
        )?;
        if let Some(row) = rows.first()
            && let Some(k) = row.get_str("key")
        {
            parent = Some(k.to_owned());
        } else if create {
            let c = create_collection(
                db,
                &name,
                parent.as_deref(),
                None,
                CreateCollectionOptions::default(),
            )?;
            parent = Some(c.key);
        } else {
            return Ok(None);
        }
    }
    Ok(parent)
}

fn is_eight_char_upper_key(s: &str) -> bool {
    s.len() == 8
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

pub fn resolve_collection(
    db: &dyn SqlBackend,
    key_or_path: &str,
    create: bool,
) -> CoreResult<Option<String>> {
    if is_eight_char_upper_key(key_or_path)
        && !db
            .query_rows(
                "SELECT 1 FROM collections WHERE key = ?",
                &[SqlValue::Text(key_or_path.to_owned())],
            )?
            .is_empty()
    {
        return Ok(Some(key_or_path.to_owned()));
    }
    resolve_collection_path(db, key_or_path, create)
}

fn collection_json(db: &dyn SqlBackend, key: &str, parents: bool) -> CoreResult<Value> {
    let rows = db.query_rows(
        "SELECT key, name, parent_key FROM collections WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let row = rows
        .first()
        .ok_or_else(|| CoreError::Sql(format!("missing collection {key}")))?;
    let mut obj = Map::new();
    obj.insert(
        "key".into(),
        Value::String(row.get_str("key").unwrap_or("").to_owned()),
    );
    obj.insert(
        "name".into(),
        Value::String(row.get_str("name").unwrap_or("").to_owned()),
    );
    if let Some(pk) = row.get_str("parent_key").filter(|s| !s.is_empty()) {
        if parents {
            obj.insert("parentCollection".into(), collection_json(db, pk, true)?);
        } else {
            obj.insert("parentCollection".into(), Value::String(pk.to_owned()));
        }
    } else {
        obj.insert("parentCollection".into(), Value::Bool(false));
    }
    Ok(Value::Object(obj))
}

fn check_library(library: Option<&Value>) -> Result<(), (i64, String)> {
    let Some(v) = library else {
        return Ok(());
    };
    if v.is_null() {
        return Ok(());
    }
    let s = match v {
        Value::String(st) => st.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    };
    if s.is_empty()
        || s == "*"
        || s == "0"
        || s == "1"
        || s.eq_ignore_ascii_case(LIBRARY_NAME)
        || s == "library"
    {
        return Ok(());
    }
    Err((INTERNAL_ERROR, format!("could not find library {s}")))
}

fn load_data(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<Value>> {
    let rows = db.query_rows(
        "SELECT data FROM items WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    let Some(raw) = rows.first().and_then(|r| r.get_str("data")) else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(raw)?))
}

fn regular_keys(db: &dyn SqlBackend) -> CoreResult<Vec<String>> {
    let rows = db.query_rows(
        "SELECT key FROM items WHERE deleted = 0 AND parent_key IS NULL AND library_id = 1 AND item_type NOT IN ('note','attachment','annotation') ORDER BY date_added, key",
        &[],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect())
}

pub fn csl_for(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<Value>> {
    let Some(d) = load_data(db, key)? else {
        return Ok(None);
    };
    let infos = get_key_infos(db, &[key.to_owned()])?;
    let ck = infos
        .get(key)
        .and_then(|o| o.as_ref())
        .map(|k| k.key.clone())
        .unwrap_or_default();
    let mut csl = item_to_csl(&d);
    csl.insert(
        "id".into(),
        Value::String(format!("http://zotero.org/users/local/items/{key}")),
    );
    csl.insert("library".into(), Value::String(LIBRARY_NAME.to_owned()));
    csl.insert("citekey".into(), Value::String(ck));
    Ok(Some(Value::Object(csl)))
}

fn val_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn quick_match(d: &Value, citekey: &str, q: &str) -> bool {
    let t = q.to_lowercase();
    let creators: Vec<String> = d
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|c| {
                    [
                        c.get("firstName").and_then(Value::as_str),
                        c.get("lastName").and_then(Value::as_str),
                        c.get("name").and_then(Value::as_str),
                    ]
                    .into_iter()
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
                })
                .collect()
        })
        .unwrap_or_default();
    let date_str = d.get("date").and_then(Value::as_str).unwrap_or("");
    let year = first_four_digits(date_str).unwrap_or("");
    let mut hay: Vec<&str> = vec![
        d.get("title").and_then(Value::as_str).unwrap_or(""),
        d.get("publicationTitle").and_then(Value::as_str).unwrap_or(""),
        d.get("shortTitle").and_then(Value::as_str).unwrap_or(""),
        d.get("court").and_then(Value::as_str).unwrap_or(""),
        year,
        citekey,
        d.get("citationKey").and_then(Value::as_str).unwrap_or(""),
    ];
    for c in &creators {
        hay.push(c.as_str());
    }
    hay.into_iter().any(|h| h.to_lowercase().contains(&t))
}

fn field_values(
    db: &dyn SqlBackend,
    d: &Value,
    field: &str,
    tags: &[String],
    citekey: &str,
) -> Vec<String> {
    let f = field.to_ascii_lowercase();
    let creators = d.get("creators").and_then(Value::as_array);
    match f.as_str() {
        "creator" => creators
            .map(|arr| {
                arr.iter()
                    .map(|c| {
                        [
                            c.get("firstName").and_then(Value::as_str),
                            c.get("lastName").and_then(Value::as_str),
                            c.get("name").and_then(Value::as_str),
                        ]
                        .into_iter()
                        .flatten()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                    })
                    .collect()
            })
            .unwrap_or_default(),
        "lastname" => creators
            .map(|arr| {
                arr.iter()
                    .map(|c| {
                        c.get("lastName")
                            .or_else(|| c.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect()
            })
            .unwrap_or_default(),
        "firstname" => creators
            .map(|arr| {
                arr.iter()
                    .map(|c| {
                        c.get("firstName")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect()
            })
            .unwrap_or_default(),
        "tag" => tags.to_vec(),
        "citationkey" | "citekey" => vec![
            citekey.to_owned(),
            d.get("citationKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        ],
        "year" => {
            let ds = d.get("date").and_then(Value::as_str).unwrap_or("");
            vec![first_four_digits(ds).unwrap_or("").to_owned()]
        }
        "itemtype" => vec![d
            .get("itemType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()],
        "collection" => {
            let colls: Vec<String> = d
                .get("collections")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let mut out = colls.clone();
            for ck in colls {
                let name = db
                    .query_rows(
                        "SELECT name FROM collections WHERE key = ?",
                        &[SqlValue::Text(ck)],
                    )
                    .ok()
                    .and_then(|r| r.first().and_then(|x| x.get_str("name").map(str::to_owned)))
                    .unwrap_or_default();
                out.push(name);
            }
            out
        }
        "dateadded" | "datemodified" => {
            vec![d.get(field).map(val_to_string).unwrap_or_default()]
        }
        _ => {
            let val = d
                .as_object()
                .and_then(|obj| {
                    obj.iter()
                        .find(|(k, _)| k.to_ascii_lowercase() == f)
                        .map(|(_, v)| val_to_string(v))
                })
                .unwrap_or_default();
            vec![val]
        }
    }
}

fn search_items_rpc(
    db: &dyn SqlBackend,
    terms: Option<&Value>,
    library: Option<&Value>,
) -> Result<Vec<String>, (i64, String)> {
    check_library(library)?;
    let keys = regular_keys(db).map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
    let Some(terms_val) = terms else {
        return Ok(keys);
    };
    if terms_val.is_null()
        || terms_val.as_str() == Some("")
        || terms_val.as_array().is_some_and(Vec::is_empty)
    {
        return Ok(keys);
    }
    if !terms_val.is_string() && !terms_val.is_array() {
        return Err((
            INVALID_PARAMETERS,
            "terms must be a string or an array of conditions".to_owned(),
        ));
    }
    let infos = get_key_infos(db, &keys).map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
    let mut any = false;
    let mut conds: Vec<Vec<Value>> = Vec::new();
    if let Some(arr) = terms_val.as_array() {
        for t in arr {
            if let Some(tuple) = t.as_array() {
                if tuple.first().and_then(Value::as_str) == Some("joinMode") {
                    any = tuple.get(1).and_then(Value::as_str) == Some("any");
                } else if tuple.len() >= 3 {
                    conds.push(tuple.clone());
                }
            }
        }
    }

    let mut out = Vec::new();
    for k in keys {
        let Some(d) = load_data(db, &k).map_err(|e| (INTERNAL_ERROR, e.to_string()))? else {
            continue;
        };
        let ck = infos
            .get(&k)
            .and_then(|o| o.as_ref())
            .map(|ki| ki.key.as_str())
            .unwrap_or("");
        if let Some(q) = terms_val.as_str() {
            if quick_match(&d, ck, q) {
                out.push(k);
            }
            continue;
        }
        let tags: Vec<String> = db
            .query_rows(
                "SELECT tag FROM item_tags WHERE item_key = ?",
                &[SqlValue::Text(k.clone())],
            )
            .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
            .into_iter()
            .filter_map(|r| r.get_str("tag").map(str::to_owned))
            .collect();

        let mut results = Vec::with_capacity(conds.len());
        for cond in &conds {
            let field = cond[0].as_str().unwrap_or("");
            let op = cond[1].as_str().unwrap_or("");
            let raw_val = &cond[2];
            let v = val_to_string(raw_val).to_lowercase();
            if field.to_ascii_lowercase().starts_with("quicksearch") {
                results.push(quick_match(&d, ck, &val_to_string(raw_val)));
                continue;
            }
            if field == "libraryID" || field == "library" {
                results.push(true);
                continue;
            }
            let vals: Vec<String> = field_values(db, &d, field, &tags, ck)
                .into_iter()
                .map(|x| x.to_lowercase())
                .collect();
            let hit = match op {
                "is" => vals.iter().any(|x| x == &v),
                "isNot" => !vals.iter().any(|x| x == &v),
                "contains" => vals.iter().any(|x| x.contains(&v)),
                "doesNotContain" => !vals.iter().any(|x| x.contains(&v)),
                "beginsWith" => vals.iter().any(|x| x.starts_with(&v)),
                _ => {
                    return Err((
                        INVALID_PARAMETERS,
                        format!("unsupported search operator {op}"),
                    ))
                }
            };
            results.push(hit);
        }
        let matched = results.is_empty()
            || if any {
                results.iter().any(|&b| b)
            } else {
                results.iter().all(|&b| b)
            };
        if matched {
            out.push(k);
        }
    }
    Ok(out)
}

pub fn check_export_target(path: &str) -> Result<(), (i64, String)> {
    if path.trim().is_empty() {
        return Err((INVALID_PARAMETERS, "path is required".to_owned()));
    }
    if !(os_is_absolute("win32", path) || os_is_absolute("linux", path)) {
        return Err((
            INVALID_PARAMETERS,
            "path must be an absolute file path".to_owned(),
        ));
    }
    if path.starts_with("\\\\") || path.starts_with("//") {
        return Err((
            INVALID_PARAMETERS,
            "network and device paths are not allowed as export targets".to_owned(),
        ));
    }
    if path.chars().any(|c| (c as u32) <= 0x1f)
        || path.chars().skip(2).any(|c| c == ':')
    {
        return Err((INVALID_PARAMETERS, "invalid export path".to_owned()));
    }
    if path.split(['/', '\\']).any(|seg| seg == "..") {
        return Err((
            INVALID_PARAMETERS,
            "export path must not contain \"..\" segments".to_owned(),
        ));
    }
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    let protected_system_dir = PROTECTED_EXPORT_DIRS.iter().any(|dir| {
        normalized.as_str() == *dir
            || normalized
                .strip_prefix(*dir)
                .is_some_and(|rest| rest.starts_with('/'))
    });
    let normalized_with_separator = format!("{normalized}/");
    let protected_sensitive_fragment = PROTECTED_EXPORT_FRAGMENTS
        .iter()
        .any(|fragment| normalized_with_separator.contains(fragment));
    if protected_system_dir || protected_sensitive_fragment {
        return Err((
            INVALID_PARAMETERS,
            "exports cannot be written into system or startup folders".to_owned(),
        ));
    }
    let ext = path
        .rsplit(['/', '\\'])
        .next()
        .and_then(|b| b.rfind('.').map(|i| b[i..].to_ascii_lowercase()))
        .unwrap_or_default();
    if !matches!(
        ext.as_str(),
        ".bib" | ".bibtex" | ".biblatex" | ".json" | ".yaml" | ".yml" | ".csl" | ".txt" | ".ris"
    ) {
        return Err((
            INVALID_PARAMETERS,
            "export files must end in .bib, .bibtex, .biblatex, .json, .yaml, .yml, .csl, .txt, .ris".to_owned(),
        ));
    }
    Ok(())
}

fn parse_aux_citations(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    // \citation{a,b}
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find("\\citation{") {
        let start = pos + rel + "\\citation{".len();
        if let Some(end_rel) = text[start..].find('}') {
            for k in text[start..start + end_rel].split(',') {
                let t = k.trim();
                if !t.is_empty() && t != "*" && seen.insert(t.to_owned()) {
                    out.push(t.to_owned());
                }
            }
            pos = start + end_rel + 1;
        } else {
            break;
        }
    }
    // \abx@aux@cite{...}{key}
    pos = 0;
    while let Some(rel) = text[pos..].find("\\abx@aux@cite{") {
        let start1 = pos + rel + "\\abx@aux@cite{".len();
        if let Some(end1) = text[start1..].find('}') {
            let after1 = start1 + end1 + 1;
            if text[after1..].starts_with('{') {
                let start2 = after1 + 1;
                if let Some(end2) = text[start2..].find('}') {
                    let t = text[start2..start2 + end2].trim();
                    if !t.is_empty() && seen.insert(t.to_owned()) {
                        out.push(t.to_owned());
                    }
                    pos = start2 + end2 + 1;
                    continue;
                }
            }
            pos = after1;
        } else {
            break;
        }
    }
    out
}

pub fn has_state_changing_method(body: &Value) -> bool {
    let one = |v: &Value| {
        v.get("method")
            .and_then(Value::as_str)
            .is_some_and(|m| {
                matches!(
                    m,
                    "autoexport.add"
                        | "collection.scanAUX"
                        | "item.regenerate_key"
                        | "items.regenerate_key"
                )
            })
    };
    match body {
        Value::Array(arr) => arr.iter().any(one),
        _ => one(body),
    }
}

pub fn rpc_parse_error(message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "error": { "code": PARSE_ERROR, "message": format!("Parse error: {message}") },
        "id": null
    })
}

fn param_names_for(method: &str) -> Option<&'static [&'static str]> {
    let norm = method.strip_prefix("items.").map(|rest| format!("item.{rest}"));
    let m = norm.as_deref().unwrap_or(method);
    Some(match m {
        "user.groups" => &["includeCollections"],
        "item.search" => &["terms", "library"],
        "item.citationkey" => &["item_keys"],
        "item.attachments" => &["citekey", "library"],
        "item.collections" => &["citekeys", "includeParents"],
        "item.notes" => &["citekeys"],
        "item.bibliography" => &["citekeys", "format", "library"],
        "item.regenerate_key" => &["citekeys", "library"],
        "item.export" => &["citekeys", "translator", "libraryID"],
        "item.pandoc_filter" => &["citekeys", "asCSL", "libraryID", "style", "locale"],
        "collection.scanAUX" => &["collection", "aux"],
        "autoexport.add" => &[
            "collection",
            "translator",
            "path",
            "displayOptions",
            "replace",
        ],
        _ => return None,
    })
}

fn canonical_method_name(method: &str) -> Option<&'static str> {
    if method == "api.ready" {
        return Some("api.ready");
    }
    if method == "user.groups" {
        return Some("user.groups");
    }
    if method == "collection.scanAUX" {
        return Some("collection.scanAUX");
    }
    if method == "autoexport.add" {
        return Some("autoexport.add");
    }
    let sub = method
        .strip_prefix("item.")
        .or_else(|| method.strip_prefix("items."))?;
    Some(match sub {
        "search" => "item.search",
        "citationkey" => "item.citationkey",
        "attachments" => "item.attachments",
        "collections" => "item.collections",
        "notes" => "item.notes",
        "bibliography" => "item.bibliography",
        "regenerate_key" => "item.regenerate_key",
        "export" => "item.export",
        "pandoc_filter" => "item.pandoc_filter",
        _ => return None,
    })
}

fn array_of_strings(v: Option<&Value>, name: &str) -> Result<Vec<String>, (i64, String)> {
    let Some(arr) = v.and_then(Value::as_array) else {
        return Err((
            INVALID_PARAMETERS,
            format!("{name} must be an array of strings"),
        ));
    };
    let mut out = Vec::with_capacity(arr.len());
    for x in arr {
        let Some(s) = x.as_str() else {
            return Err((
                INVALID_PARAMETERS,
                format!("{name} must be an array of strings"),
            ));
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn strip_at(s: &str) -> &str {
    s.strip_prefix('@').unwrap_or(s)
}

fn handle_one_rpc(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    host: &mut dyn BbtHost,
    req: &Value,
    read_only: bool,
) -> Value {
    let Some(obj) = req.as_object() else {
        return json!({ "jsonrpc": "2.0", "error": { "code": INVALID_REQUEST, "message": "Invalid Request" }, "id": null });
    };
    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return json!({ "jsonrpc": "2.0", "error": { "code": INVALID_REQUEST, "message": "Invalid Request" }, "id": null });
    }
    let Some(method_raw) = obj.get("method").and_then(Value::as_str) else {
        return json!({ "jsonrpc": "2.0", "error": { "code": INVALID_REQUEST, "message": "Invalid Request" }, "id": null });
    };

    if read_only
        && matches!(
            method_raw,
            "autoexport.add"
                | "collection.scanAUX"
                | "item.regenerate_key"
                | "items.regenerate_key"
        )
    {
        return json!({
            "jsonrpc": "2.0",
            "error": { "code": INVALID_REQUEST, "message": format!("{method_raw} changes data and must be sent with POST") },
            "id": id
        });
    }

    let Some(method) = canonical_method_name(method_raw) else {
        return json!({
            "jsonrpc": "2.0",
            "error": { "code": METHOD_NOT_FOUND, "message": format!("Method not found: {method_raw}") },
            "id": id
        });
    };

    let mut params: Vec<Value> = Vec::new();
    match obj.get("params") {
        None | Some(Value::Null) => {}
        Some(Value::Array(arr)) => params = arr.clone(),
        Some(Value::Object(map)) => {
            let names = param_names_for(method_raw).unwrap_or(&[]);
            for (k, v) in map {
                let Some(idx) = names.iter().position(|&n| n == k) else {
                    return json!({
                        "jsonrpc": "2.0",
                        "error": { "code": INVALID_PARAMETERS, "message": format!("unsupported argument {k} for {method_raw}") },
                        "id": id
                    });
                };
                if params.len() <= idx {
                    params.resize(idx + 1, Value::Null);
                }
                params[idx] = v.clone();
            }
        }
        Some(_) => {}
    }

    let param = |idx: usize| params.get(idx).filter(|v| !v.is_null());
    let mut run = || -> Result<Value, (i64, String)> {
        match method {
            "api.ready" => Ok(json!({ "zotero": "7.0.0", "betterbibtex": "zotero-next" })),
            "user.groups" => {
                let inc = param(0).and_then(Value::as_bool).unwrap_or(false);
                let colls = if inc {
                    let rows = db
                        .query_rows(
                            "SELECT key FROM collections WHERE library_id = 1 ORDER BY name",
                            &[],
                        )
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                    let mut list = Vec::with_capacity(rows.len());
                    for r in rows {
                        if let Some(k) = r.get_str("key") {
                            list.push(
                                collection_json(db, k, false)
                                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?,
                            );
                        }
                    }
                    Value::Array(list)
                } else {
                    Value::Null
                };
                Ok(json!([{ "id": 1, "name": LIBRARY_NAME, "collections": colls }]))
            }
            "item.search" => {
                let keys = search_items_rpc(db, param(0), param(1))?;
                let mut out = Vec::with_capacity(keys.len());
                for k in keys {
                    if let Some(csl) = csl_for(db, &k).map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                    {
                        out.push(csl);
                    }
                }
                Ok(Value::Array(out))
            }
            "item.citationkey" => {
                let keys: Vec<String> = if param(0).and_then(Value::as_str) == Some("selected") {
                    host.selected_item_keys()
                } else {
                    array_of_strings(params.first(), "item_keys")?
                };
                let mut bare = Vec::with_capacity(keys.len());
                for k in &keys {
                    if let Some((lib, item_k)) = k.split_once(':') {
                        if lib.trim().parse::<i64>().is_err() {
                            return Err((
                                INTERNAL_ERROR,
                                format!("Could not parse library ID from {k}"),
                            ));
                        }
                        bare.push(item_k.to_owned());
                    } else {
                        bare.push(k.clone());
                    }
                }
                let infos =
                    get_key_infos(db, &bare).map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                let mut out = Map::new();
                for (k, b) in keys.iter().zip(bare.iter()) {
                    let val = infos
                        .get(b)
                        .and_then(|o| o.as_ref())
                        .map(|ki| Value::String(ki.key.clone()))
                        .unwrap_or(Value::Null);
                    out.insert(k.clone(), val);
                }
                Ok(Value::Object(out))
            }
            "item.attachments" => {
                check_library(param(1))?;
                let raw_ck = params.first().map(val_to_string).unwrap_or_default();
                let found = items_for_citekey(db, strip_at(&raw_ck), USER_LIBRARY)
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                if found.is_empty() {
                    return Err((INVALID_PARAMETERS, format!("{raw_ck} not found")));
                }
                let rows = db
                    .query_rows(
                        "SELECT i.key, a.path FROM items i JOIN attachments a ON a.item_key = i.key
                         WHERE i.parent_key = ? AND i.deleted = 0 ORDER BY i.date_added, i.key",
                        &[SqlValue::Text(found[0].clone())],
                    )
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                let out: Vec<Value> = rows
                    .into_iter()
                    .map(|r| {
                        let k = r.get_str("key").unwrap_or("");
                        let p = r
                            .get_str("path")
                            .map(|s| Value::String(s.to_owned()))
                            .unwrap_or(Value::Bool(false));
                        json!({
                            "open": format!("zotero://open-pdf/library/items/{k}"),
                            "path": p
                        })
                    })
                    .collect();
                Ok(Value::Array(out))
            }
            "item.collections" => {
                let citekeys = array_of_strings(params.first(), "citekeys")?;
                let inc_parents = param(1).and_then(Value::as_bool).unwrap_or(false);
                let mut out = Map::new();
                for raw in citekeys {
                    let ck = strip_at(&raw);
                    let found = items_for_citekey(db, ck, USER_LIBRARY)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                    if found.is_empty() {
                        return Err((INVALID_PARAMETERS, format!("zero matches for {ck}")));
                    }
                    for key in found {
                        let d =
                            load_data(db, &key).map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                        let mut list = Vec::new();
                        if let Some(colls) =
                            d.as_ref().and_then(|v| v.get("collections")).and_then(Value::as_array)
                        {
                            for c in colls {
                                if let Some(c_str) = c.as_str()
                                    && !db
                                        .query_rows(
                                            "SELECT 1 FROM collections WHERE key = ?",
                                            &[SqlValue::Text(c_str.to_owned())],
                                        )
                                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                                        .is_empty()
                                {
                                    list.push(
                                        collection_json(db, c_str, inc_parents)
                                            .map_err(|e| (INTERNAL_ERROR, e.to_string()))?,
                                    );
                                }
                            }
                        }
                        out.insert(ck.to_owned(), Value::Array(list));
                    }
                }
                Ok(Value::Object(out))
            }
            "item.notes" => {
                let citekeys = array_of_strings(params.first(), "citekeys")?;
                let mut out = Map::new();
                for raw in citekeys {
                    let ck = strip_at(&raw);
                    let found = items_for_citekey(db, ck, USER_LIBRARY)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                    if found.is_empty() {
                        return Err((INVALID_PARAMETERS, format!("zero matches for {ck}")));
                    }
                    for key in found {
                        let rows = db
                            .query_rows(
                                "SELECT data FROM items WHERE parent_key = ? AND item_type = 'note' AND deleted = 0 ORDER BY date_added",
                                &[SqlValue::Text(key)],
                            )
                            .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                        let notes: Vec<Value> = rows
                            .into_iter()
                            .map(|r| {
                                let note = r
                                    .get_str("data")
                                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                    .and_then(|v| {
                                        v.get("note")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned)
                                    })
                                    .unwrap_or_default();
                                Value::String(note)
                            })
                            .collect();
                        out.insert(ck.to_owned(), Value::Array(notes));
                    }
                }
                Ok(Value::Object(out))
            }
            "item.bibliography" => {
                check_library(param(2))?;
                let citekeys = array_of_strings(params.first(), "citekeys")?;
                let f = param(1).and_then(Value::as_object);
                let style = if let Some(id) = f.and_then(|m| m.get("id")).and_then(Value::as_str) {
                    id.strip_prefix("https://www.zotero.org/styles/")
                        .or_else(|| id.strip_prefix("http://www.zotero.org/styles/"))
                        .unwrap_or(id)
                        .to_owned()
                } else if f.and_then(|m| m.get("quickCopy")).and_then(Value::as_bool) == Some(true)
                {
                    host.quick_copy_style()
                } else {
                    return Err((INVALID_PARAMETERS, "no style specified".to_owned()));
                };
                if style.is_empty() {
                    return Err((INVALID_PARAMETERS, "no style specified".to_owned()));
                }
                let mut keys = Vec::new();
                for ck in citekeys {
                    if let Some(first) = items_for_citekey(db, strip_at(&ck), USER_LIBRARY)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                        .into_iter()
                        .next()
                    {
                        keys.push(first);
                    }
                }
                let content_type = f
                    .and_then(|m| m.get("contentType"))
                    .and_then(Value::as_str)
                    .unwrap_or("text");
                let locale = f
                    .and_then(|m| m.get("locale"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let formatted = host
                    .format_cite(db, &keys, Some(&style), locale, "bibliography", content_type)
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                Ok(Value::String(formatted))
            }
            "item.regenerate_key" => {
                check_library(param(1))?;
                let citekeys = array_of_strings(params.first(), "citekeys")?;
                let mut out = Map::new();
                for raw in citekeys {
                    let ck = strip_at(&raw);
                    let found = items_for_citekey(db, ck, USER_LIBRARY)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                    let Some(first) = found.into_iter().next() else {
                        out.insert(raw, Value::Null);
                        continue;
                    };
                    refresh_keys(db, Some(std::slice::from_ref(&first)))
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                    let new_k = get_key_infos(db, std::slice::from_ref(&first))
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                        .get(&first)
                        .and_then(|o| o.as_ref())
                        .map(|ki| ki.key.clone())
                        .unwrap_or_else(|| ck.to_owned());
                    out.insert(raw, Value::String(new_k));
                }
                Ok(Value::Object(out))
            }
            "item.export" => {
                check_library(param(2))?;
                let list: Vec<String> = array_of_strings(params.first(), "citekeys")?
                    .into_iter()
                    .map(|s| strip_at(&s).to_owned())
                    .collect();
                let tr_raw = params.get(1).map(val_to_string).unwrap_or_default();
                let Some(format) = translator_format(&tr_raw) else {
                    return Err((
                        INVALID_PARAMETERS,
                        format!("Unknown translator '{tr_raw}'"),
                    ));
                };
                let mut missing = Vec::new();
                let mut duplicates = Vec::new();
                let mut keys = Vec::new();
                for ck in &list {
                    let found = items_for_citekey(db, ck, USER_LIBRARY)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                    if found.is_empty() {
                        missing.push(ck.clone());
                    } else if found.len() > 1 {
                        duplicates.push(ck.clone());
                    } else {
                        keys.push(found[0].clone());
                    }
                }
                if !missing.is_empty() || !duplicates.is_empty() {
                    let mut parts = Vec::new();
                    if !missing.is_empty() {
                        parts.push(format!("not found: {}", missing.join(", ")));
                    }
                    if !duplicates.is_empty() {
                        parts.push(format!("duplicates found: {}", duplicates.join(", ")));
                    }
                    return Err((INVALID_PARAMETERS, parts.join("\n")));
                }
                let items = gather_bbt_items(
                    db,
                    Some(&keys),
                    None,
                    false,
                    host.base_dir().as_deref(),
                )
                .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                let exported = export_better_format(db, format, &items, &BibOptions::default())
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                Ok(Value::String(exported))
            }
            "item.pandoc_filter" => {
                let lib_arg = param(2).and_then(|v| {
                    v.as_array().and_then(|a| a.first()).or(Some(v))
                });
                check_library(lib_arg)?;
                let raw_cks = array_of_strings(params.first(), "citekeys")?;
                let as_csl = param(1).and_then(Value::as_bool).unwrap_or(false);
                let mut seen = HashSet::new();
                let mut errors = Map::new();
                let mut items = Map::new();
                for raw in raw_cks {
                    let ck = strip_at(&raw).to_owned();
                    if !seen.insert(ck.clone()) {
                        continue;
                    }
                    let found = items_for_citekey(db, &ck, USER_LIBRARY)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                    if found.len() != 1 {
                        errors.insert(ck, Value::from(found.len() as i64));
                        continue;
                    }
                    let ik = &found[0];
                    let Some(d) = load_data(db, ik).map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                    else {
                        errors.insert(ck, Value::from(0));
                        continue;
                    };
                    if as_csl {
                        let mut csl = item_to_csl(&d);
                        csl.insert("id".into(), Value::String(ck.clone()));
                        csl.insert("citation-key".into(), Value::String(ck.clone()));
                        let authors: Vec<String> = d
                            .get("creators")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter(|c| {
                                        c.get("creatorType").and_then(Value::as_str)
                                            == Some("author")
                                    })
                                    .map(|c| {
                                        c.get("lastName")
                                            .or_else(|| c.get("name"))
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_owned()
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        csl.insert(
                            "custom".into(),
                            json!({ "itemID": ik, "author": authors.join(", ") }),
                        );
                        items.insert(ck, Value::Object(csl));
                    } else {
                        let mut full = d.as_object().cloned().unwrap_or_default();
                        full.insert("citationKey".into(), Value::String(ck.clone()));
                        items.insert(ck, Value::Object(full));
                    }
                }
                Ok(json!({ "errors": errors, "items": items }))
            }
            "collection.scanAUX" => {
                let Some(coll) = params.first().and_then(Value::as_str) else {
                    return Err((
                        INVALID_PARAMETERS,
                        "collection and aux must be strings".to_owned(),
                    ));
                };
                let Some(aux) = params.get(1).and_then(Value::as_str) else {
                    return Err((
                        INVALID_PARAMETERS,
                        "collection and aux must be strings".to_owned(),
                    ));
                };
                if !aux.to_ascii_lowercase().ends_with(".aux")
                    || aux.starts_with('\\')
                    || aux.starts_with("//")
                {
                    return Err((
                        INVALID_PARAMETERS,
                        "aux must be a local .aux file".to_owned(),
                    ));
                }
                if aux.split(['/', '\\']).any(|seg| seg == "..") {
                    return Err((
                        INVALID_PARAMETERS,
                        "aux path must not contain \"..\" segments".to_owned(),
                    ));
                }
                if !fs.exists(aux) {
                    return Err((INVALID_PARAMETERS, format!("{aux} does not exist")));
                }
                const MAX_AUX_BYTES: u64 = 16 * 1024 * 1024;
                if fs
                    .file_size(aux)
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                    > MAX_AUX_BYTES
                {
                    return Err((INVALID_PARAMETERS, "aux file is too large".to_owned()));
                }
                let text = fs
                    .read_to_string(aux)
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                let cited = parse_aux_citations(&text);
                let key = resolve_collection_path(db, coll, true)
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                    .ok_or_else(|| {
                        (INVALID_PARAMETERS, "collection path is empty".to_owned())
                    })?;
                let existing: Vec<String> = db
                    .query_rows(
                        "SELECT item_key FROM collection_items WHERE collection_key = ?",
                        &[SqlValue::Text(key.clone())],
                    )
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                    .into_iter()
                    .filter_map(|r| r.get_str("item_key").map(str::to_owned))
                    .collect();
                if !existing.is_empty() {
                    remove_items_from_collection(db, &key, &existing)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                }
                let mut item_keys = Vec::new();
                for ck in cited {
                    if let Some(first) = items_for_citekey(db, &ck, USER_LIBRARY)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                        .into_iter()
                        .next()
                    {
                        item_keys.push(first);
                    }
                }
                if !item_keys.is_empty() {
                    add_items_to_collection(db, &key, &item_keys)
                        .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                }
                Ok(json!({ "libraryID": 1, "key": key }))
            }
            "autoexport.add" => {
                let coll = params.first().map(val_to_string).unwrap_or_default();
                let tr_raw = params.get(1).map(val_to_string).unwrap_or_default();
                let path = params.get(2).map(val_to_string).unwrap_or_default();
                let Some(format) = translator_format(&tr_raw) else {
                    return Err((
                        INVALID_PARAMETERS,
                        format!("Unknown translator '{tr_raw}'"),
                    ));
                };
                check_export_target(&path)?;
                let key = resolve_collection_path(db, &coll, true)
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?
                    .ok_or_else(|| {
                        (INVALID_PARAMETERS, "collection path is empty".to_owned())
                    })?;
                let existing = db
                    .query_rows(
                        "SELECT id, format, scope_key FROM bbt_autoexport WHERE path = ?",
                        &[SqlValue::Text(path.clone())],
                    )
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                let replace = param(4).and_then(Value::as_bool).unwrap_or(false);
                if let Some(ex) = existing.first() {
                    let ex_id = ex.get_i64("id").unwrap_or(0);
                    let ex_fmt = ex.get_str("format").unwrap_or("");
                    let ex_scope = ex.get_str("scope_key");
                    if ex_fmt == format.as_str() && ex_scope == Some(key.as_str()) {
                        return Ok(json!({ "libraryID": 1, "key": key, "id": ex_id }));
                    }
                    if !replace {
                        return Err((
                            INVALID_PARAMETERS,
                            "Auto-export exists with incompatible parameters, but no 'replace' was requested".to_owned(),
                        ));
                    }
                    db.execute(
                        "DELETE FROM bbt_autoexport WHERE id = ?",
                        &[SqlValue::Integer(ex_id)],
                    )
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                }
                let inc_notes = param(3)
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("exportNotes"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let opts_json = json!({ "includeNotes": inc_notes }).to_string();
                db.execute(
                    "INSERT INTO bbt_autoexport(path, format, scope_type, scope_key, trigger, options) VALUES(?, ?, 'collection', ?, 'change', ?)",
                    &[
                        SqlValue::Text(path),
                        SqlValue::Text(format.as_str().to_owned()),
                        SqlValue::Text(key.clone()),
                        SqlValue::Text(opts_json),
                    ],
                )
                .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                let id = db
                    .last_insert_rowid()
                    .map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
                Ok(json!({ "libraryID": 1, "key": key, "id": id }))
            }
            _ => Err((METHOD_NOT_FOUND, format!("Method not found: {method_raw}"))),
        }
    };

    match run() {
        Ok(res) => json!({ "jsonrpc": "2.0", "result": res, "id": id }),
        Err((code, msg)) => {
            json!({ "jsonrpc": "2.0", "error": { "code": code, "message": msg }, "id": id })
        }
    }
}

pub fn handle_rpc(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    host: &mut dyn BbtHost,
    body: &Value,
    read_only: bool,
) -> Value {
    match body {
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|r| handle_one_rpc(db, fs, host, r, read_only))
                .collect(),
        ),
        other => handle_one_rpc(db, fs, host, other, read_only),
    }
}

// -----------------------------------------------------------------------------
// HTTP endpoints (bbt/http.ts)
// -----------------------------------------------------------------------------

pub fn host_is_loopback_header(host: Option<&str>) -> bool {
    let Some(h) = host else {
        return true;
    };
    let low = h.trim().to_ascii_lowercase();
    if low.is_empty() {
        return true;
    }
    let bare = if let Some(rest) = low.strip_prefix('[') {
        rest.split(']')
            .next()
            .map(|inner| format!("[{inner}]"))
            .unwrap_or_default()
    } else {
        low.split(':').next().unwrap_or("").to_owned()
    };
    matches!(bare.as_str(), "127.0.0.1" | "localhost" | "[::1]")
}

pub fn browser_rejected(req: &ApiRequest) -> bool {
    if header(req, "origin").is_some() {
        return true;
    }
    let site = header(req, "sec-fetch-site")
        .unwrap_or("")
        .to_ascii_lowercase();
    if site == "cross-site" || site == "same-site" {
        return true;
    }
    !host_is_loopback_header(header(req, "host"))
}

fn decode_pct(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

pub fn query_params(raw_query: Option<&str>, fallback: &BTreeMap<String, String>) -> (BTreeMap<String, String>, String) {
    if let Some(q) = raw_query {
        let q = q.strip_prefix('?').unwrap_or(q);
        let mut params = BTreeMap::new();
        let mut bare = String::new();
        for pair in q.split('&').filter(|s| !s.is_empty()) {
            if let Some((rk, rv)) = pair.split_once('=') {
                let k = decode_pct(rk);
                let v = decode_pct(rv);
                if v.is_empty() && bare.is_empty() {
                    bare = k.clone();
                }
                params.insert(k, v);
            } else {
                let k = decode_pct(pair);
                if bare.is_empty() {
                    bare = k.clone();
                }
                params.insert(k, String::new());
            }
        }
        return (params, bare);
    }
    let bare = fallback
        .iter()
        .find(|(_, v)| v.is_empty())
        .map(|(k, _)| k.clone())
        .unwrap_or_default();
    (fallback.clone(), bare)
}

fn is_on(v: Option<&str>) -> bool {
    let Some(s) = v else {
        return false;
    };
    !matches!(
        s.to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off" | "n"
    )
}

fn format_for(ext: &str) -> CoreResult<BbtExportFormat> {
    translator_format(ext).ok_or_else(|| {
        CoreError::http(
            404,
            format!("Could not export bibliography: unsupported format \"{ext}\" (use bibtex, biblatex, bib, json, csljson, yaml, cslyaml)"),
        )
    })
}

fn render_export(
    db: &dyn SqlBackend,
    host: &dyn BbtHost,
    format: BbtExportFormat,
    params: &BTreeMap<String, String>,
    collection_key: Option<&str>,
    keys: Option<&[String]>,
) -> CoreResult<String> {
    let include_notes = params.contains_key("exportNotes")
        && is_on(params.get("exportNotes").map(String::as_str));
    let items = gather_bbt_items(
        db,
        keys,
        collection_key,
        include_notes,
        host.base_dir().as_deref(),
    )?;
    export_better_format(
        db,
        format,
        &items,
        &BibOptions {
            include_notes: Some(include_notes),
            ..Default::default()
        },
    )
}

fn picks_for(db: &dyn SqlBackend, tokens: &[&str]) -> CoreResult<Vec<Pick>> {
    let eight_char: Vec<String> = tokens
        .iter()
        .filter(|t| is_eight_char_upper_key(t))
        .map(|s| (*s).to_owned())
        .collect();
    let infos = get_key_infos(db, &eight_char)?;
    let mut out = Vec::with_capacity(tokens.len());
    for &raw in tokens {
        let t = strip_at(raw);
        let found = items_for_citekey(db, t, USER_LIBRARY)?;
        if let Some(by_key) = found.into_iter().next() {
            out.push(Pick {
                item_key: by_key,
                citation_key: t.to_owned(),
                ..Default::default()
            });
        } else if let Some(Some(info)) = infos.get(t) {
            out.push(Pick {
                item_key: t.to_owned(),
                citation_key: info.key.clone(),
                ..Default::default()
            });
        } else {
            return Err(CoreError::http(404, format!("no item found for \"{t}\"")));
        }
    }
    Ok(out)
}

fn parse_library_bare(bare: &str) -> Option<&str> {
    // /?(?:([0-9]+)/)?library.([-0-9a-z]+)$
    let s = bare.strip_prefix('/').unwrap_or(bare);
    let rest = if let Some((first, after)) = s.split_once('/') {
        if !first.is_empty() && first.bytes().all(|b| b.is_ascii_digit()) {
            after
        } else {
            return None;
        }
    } else {
        s
    };
    let ext = rest.strip_prefix("library.")?;
    if !ext.is_empty()
        && ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        Some(ext)
    } else {
        None
    }
}

fn parse_collection_bare(bare: &str) -> Option<(String, &str)> {
    // ^/(?:(\d+)/)?(.*)\.([-0-9a-z]+)$
    let s = bare.strip_prefix('/')?;
    let rest = if let Some((first, after)) = s.split_once('/') {
        if !first.is_empty() && first.bytes().all(|b| b.is_ascii_digit()) {
            after
        } else {
            s
        }
    } else {
        s
    };
    let dot = rest.rfind('.')?;
    let path_part = &rest[..dot];
    let ext = &rest[dot + 1..];
    if ext.is_empty()
        || !ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some((decode_pct(path_part), ext))
}

fn is_json_content_type(ct: &str) -> bool {
    let media = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if media == "json" || media == "json-rpc" {
        return true;
    }
    if let Some((_, sub)) = media.split_once('/') {
        return sub == "json" || sub == "json-rpc" || sub.ends_with("+json") || sub.ends_with("+json-rpc");
    }
    false
}

/// Handle `/better-bibtex/*` endpoints on port 23119. Returns `None` for other paths.
pub fn handle_bbt_request(
    db: &dyn SqlBackend,
    fs: &dyn FsBackend,
    host: &mut dyn BbtHost,
    req: &ApiRequest,
    raw_query: Option<&str>,
) -> Option<ApiResponse> {
    if !req.path.starts_with("/better-bibtex/") {
        return None;
    }
    let method = req.method.to_ascii_uppercase();
    if method != "GET" && method != "POST" && method != "HEAD" {
        return None;
    }
    let known_route = matches!(
        req.path.as_str(),
        "/better-bibtex/cayw"
            | "/better-bibtex/json-rpc"
            | "/better-bibtex/export/library"
            | "/better-bibtex/library"
            | "/better-bibtex/export/collection"
            | "/better-bibtex/collection"
            | "/better-bibtex/export/selected"
            | "/better-bibtex/select"
            | "/better-bibtex/export/item"
            | "/better-bibtex/export"
    );
    if !known_route {
        return None;
    }
    if browser_rejected(req) {
        return Some(text_response(
            403,
            "text/plain; charset=utf-8",
            "browser access to Better BibTeX endpoints is not allowed",
        ));
    }

    let (params, bare) = query_params(raw_query, &req.query);
    let err_resp = |e: CoreError| -> ApiResponse {
        match e {
            CoreError::Http { status, message, .. } => {
                text_response(status, "text/plain; charset=utf-8", message)
            }
            other => text_response(500, "text/plain; charset=utf-8", other.to_string()),
        }
    };

    let result: CoreResult<ApiResponse> = (|| {
        match req.path.as_str() {
            "/better-bibtex/cayw" => {
                if params.contains_key("probe") {
                    return Ok(text_response(200, "text/plain; charset=utf-8", "ready"));
                }
                let raw_list = params
                    .get("items")
                    .or_else(|| params.get("citekeys"))
                    .map(String::as_str)
                    .unwrap_or("");
                let tokens: Vec<&str> = raw_list
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let picks = if !tokens.is_empty() {
                    picks_for(db, &tokens)?
                } else if params.contains_key("selected")
                    && is_on(
                        params
                            .get("selected")
                            .map(String::as_str)
                            .filter(|s| !s.is_empty())
                            .or(Some("true")),
                    )
                {
                    let keys = host.selected_item_keys();
                    let infos = get_key_infos(db, &keys)?;
                    let p: Vec<Pick> = keys
                        .into_iter()
                        .filter_map(|k| {
                            infos
                                .get(&k)
                                .and_then(|o| o.as_ref())
                                .map(|ki| Pick {
                                    item_key: k,
                                    citation_key: ki.key.clone(),
                                    ..Default::default()
                                })
                        })
                        .collect();
                    if p.is_empty() {
                        return Ok(text_response(200, "text/plain; charset=utf-8", ""));
                    }
                    p
                } else {
                    if !host.has_picker() {
                        return Ok(text_response(
                            503,
                            "text/plain; charset=utf-8",
                            "no citation picker is available in this Zinc window; pass ?selected=1 or ?items=<citekey,...>",
                        ));
                    }
                    let fmt = params
                        .get("format")
                        .map(String::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("cite");
                    let Some(picked) = host.pick_interactively(fmt, &params) else {
                        return Ok(text_response(200, "text/plain; charset=utf-8", ""));
                    };
                    if picked.is_empty() {
                        return Ok(text_response(200, "text/plain; charset=utf-8", ""));
                    }
                    let item_keys: Vec<String> = picked.iter().map(|p| p.item_key.clone()).collect();
                    let infos = get_key_infos(db, &item_keys)?;
                    picked
                        .into_iter()
                        .map(|mut p| {
                            if p.citation_key.is_empty() {
                                p.citation_key = infos
                                    .get(&p.item_key)
                                    .and_then(|o| o.as_ref())
                                    .map(|ki| ki.key.clone())
                                    .unwrap_or_else(|| p.item_key.clone());
                            }
                            p
                        })
                        .collect()
                };

                let (body, ct) = cayw_output(db, &picks, &params, host)?;
                if params.get("clipboard").is_some_and(|c| !c.is_empty()) {
                    host.copy_to_clipboard(&body);
                }
                Ok(text_response(200, ct, body))
            }
            "/better-bibtex/json-rpc" => {
                let is_get = method == "GET" || method == "HEAD";
                let parsed: Result<Value, String> = if is_get {
                    let q_str = raw_query
                        .map(|q| decode_pct(q.strip_prefix('?').unwrap_or(q)))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| bare.clone());
                    serde_json::from_str(&q_str).map_err(|e| e.to_string())
                } else {
                    serde_json::from_slice(req.body.as_deref().unwrap_or(&[]))
                        .map_err(|e| e.to_string())
                };
                let body = match parsed {
                    Ok(v) => v,
                    Err(msg) => {
                        return Ok(zn_base::http::json_response(200, &rpc_parse_error(&msg)));
                    }
                };
                if !is_get && has_state_changing_method(&body) {
                    let ct = header(req, "content-type").unwrap_or("");
                    if !is_json_content_type(ct) {
                        return Ok(zn_base::http::json_response(
                            415,
                            &json!({
                                "jsonrpc": "2.0",
                                "error": { "code": INVALID_REQUEST, "message": "state-changing methods need Content-Type: application/json" },
                                "id": null
                            }),
                        ));
                    }
                }
                let resp = handle_rpc(db, fs, host, &body, is_get);
                Ok(zn_base::http::json_response(200, &resp))
            }
            "/better-bibtex/export/library" | "/better-bibtex/library" => {
                let Some(ext) = parse_library_bare(&bare) else {
                    return Err(CoreError::http(
                        400,
                        format!("no library/translator found in {bare}"),
                    ));
                };
                let fmt = format_for(ext)?;
                let body = render_export(db, host, fmt, &params, None, None)?;
                Ok(text_response(200, "text/plain; charset=utf-8", body))
            }
            "/better-bibtex/export/collection" | "/better-bibtex/collection" => {
                let Some((coll_path, ext)) = parse_collection_bare(&bare) else {
                    return Err(CoreError::http(
                        400,
                        format!("no library/path/translator found in {bare}"),
                    ));
                };
                let key = resolve_collection(db, &coll_path, false)?.ok_or_else(|| {
                    CoreError::http(
                        404,
                        format!("Could not export bibliography: path '{coll_path}' not found"),
                    )
                })?;
                let fmt = format_for(ext)?;
                let body = render_export(db, host, fmt, &params, Some(&key), None)?;
                Ok(text_response(200, "text/plain; charset=utf-8", body))
            }
            "/better-bibtex/export/selected" | "/better-bibtex/select" => {
                if bare.is_empty() {
                    return Err(CoreError::http(
                        404,
                        "Could not export bibliography: no format",
                    ));
                }
                let keys = host.selected_item_keys();
                if keys.is_empty() {
                    return Err(CoreError::http(
                        404,
                        "Could not export bibliography: no selection",
                    ));
                }
                let fmt = format_for(&bare)?;
                let body = render_export(db, host, fmt, &params, None, Some(&keys))?;
                Ok(text_response(200, "text/plain; charset=utf-8", body))
            }
            "/better-bibtex/export/item" => {
                let mut seen = HashSet::new();
                let citation_keys: Vec<String> = params
                    .get("citationKeys")
                    .map(|s| {
                        s.split(',')
                            .filter(|x| !x.is_empty())
                            .filter(|x| seen.insert((*x).to_owned()))
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                if citation_keys.is_empty() {
                    return Err(CoreError::http(500, "no citation keys provided"));
                }
                let tr_name = params
                    .get("translator")
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| CoreError::http(500, "no translator selected"))?;
                let fmt = translator_format(tr_name).ok_or_else(|| {
                    CoreError::http(500, format!("translator {tr_name} not found"))
                })?;

                let mut ck_to_item: BTreeMap<String, String> = BTreeMap::new();
                let mut errors: Map<String, Value> = Map::new();
                for ck in &citation_keys {
                    let found = items_for_citekey(db, ck, USER_LIBRARY)?;
                    if found.is_empty() {
                        errors.insert(ck.clone(), Value::String("not found".to_owned()));
                    } else if found.len() == 1 {
                        ck_to_item.insert(ck.clone(), found[0].clone());
                    } else {
                        errors.insert(
                            ck.clone(),
                            Value::String(format!("{} items found with key \"{ck}\"", found.len())),
                        );
                    }
                }
                if ck_to_item.is_empty() {
                    return Err(CoreError::http(500, "no items found"));
                }
                let item_keys: Vec<String> = ck_to_item.values().cloned().collect();
                let include_notes = params.contains_key("exportNotes")
                    && is_on(params.get("exportNotes").map(String::as_str));
                let items = gather_bbt_items(
                    db,
                    Some(&item_keys),
                    None,
                    include_notes,
                    host.base_dir().as_deref(),
                )?;
                let mut contents = export_better_format(
                    db,
                    fmt,
                    &items,
                    &BibOptions {
                        include_notes: Some(include_notes),
                        ..Default::default()
                    },
                )?;

                if params.get("pandocFilterData").is_some_and(|v| !v.is_empty()) {
                    let filtered: Vec<Map<String, Value>> =
                        if fmt == BbtExportFormat::BetterCslJson {
                            serde_json::from_str(&contents)?
                        } else {
                            items
                                .iter()
                                .map(|i| {
                                    let mut csl = item_to_csl(&i.data);
                                    let ik = i.data.get("key").and_then(Value::as_str).unwrap_or("");
                                    if let Some((ck, _)) = ck_to_item.iter().find(|(_, v)| *v == ik) {
                                        csl.insert("id".into(), Value::String(ck.clone()));
                                    }
                                    csl
                                })
                                .collect()
                        };
                    let mut resp_items = Map::new();
                    let mut resp_zotero = Map::new();
                    for item in filtered {
                        let ck = item
                            .get("citation-key")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        if let Some(ik) = ck_to_item.get(&ck) {
                            resp_zotero.insert(
                                ck.clone(),
                                json!({
                                    "itemID": ik,
                                    "uri": format!("http://zotero.org/users/local/items/{ik}")
                                }),
                            );
                        }
                        resp_items.insert(ck, Value::Object(item));
                    }
                    contents = serde_json::to_string(&json!({
                        "items": resp_items,
                        "zotero": resp_zotero,
                        "errors": errors,
                    }))?;
                }
                Ok(text_response(200, "text/plain; charset=utf-8", contents))
            }
            "/better-bibtex/export" => {
                let mut path = bare.trim_start_matches('/').to_owned();
                if path.is_empty() {
                    return Err(CoreError::http(
                        404,
                        "Could not export bibliography: no path",
                    ));
                }
                let Some(dot) = path.rfind('.') else {
                    return Err(CoreError::http(
                        404,
                        "Could not export bibliography: no type",
                    ));
                };
                let ext = path[dot + 1..].to_owned();
                if ext.is_empty() || ext.contains('/') {
                    return Err(CoreError::http(
                        404,
                        "Could not export bibliography: no type",
                    ));
                }
                let fmt = format_for(&ext)?;
                path.truncate(dot);

                if let Some((first, rest)) = path.split_once('/')
                    && let Some((kind, id_part)) = first.split_once(';')
                    && (kind == "group" || kind == "library")
                    && (id_part.starts_with("id:") || id_part.starts_with("name:"))
                {
                    let val = id_part.split_once(':').map(|(_, v)| v).unwrap_or("");
                    if kind == "group" {
                        return Err(CoreError::http(
                            404,
                            format!("Could not export bibliography: group {val} does not exist (Zinc has a single library)"),
                        ));
                    }
                    path = rest.to_owned();
                }

                let mut name = LIBRARY_NAME.to_owned();
                let body = if path == "collection" || path.starts_with("collection/") || path.starts_with("collection;") {
                    let target = if let Some(after_semi) = path.strip_prefix("collection;") {
                        if let Some((spec, rest)) = after_semi.split_once('/') {
                            if let Some(k) = spec.strip_prefix("key:") {
                                k.to_owned()
                            } else {
                                decode_pct(rest)
                            }
                        } else {
                            decode_pct(after_semi)
                        }
                    } else if let Some(rest) = path.strip_prefix("collection/") {
                        decode_pct(rest)
                    } else {
                        String::new()
                    };
                    let key = resolve_collection(db, &target, false)?.ok_or_else(|| {
                        CoreError::http(
                            404,
                            format!("Could not export bibliography: path '{path}' not found"),
                        )
                    })?;
                    name = db
                        .query_rows(
                            "SELECT name FROM collections WHERE key = ?",
                            &[SqlValue::Text(key.clone())],
                        )?
                        .first()
                        .and_then(|r| r.get_str("name"))
                        .unwrap_or(LIBRARY_NAME)
                        .to_owned();
                    render_export(db, host, fmt, &params, Some(&key), None)?
                } else {
                    render_export(db, host, fmt, &params, None, None)?
                };
                let mut res = text_response(200, "text/plain; charset=utf-8", body);
                res.headers.insert(
                    "Content-Disposition".to_owned(),
                    format!(
                        "attachment; filename={}",
                        serde_json::to_string(&format!("{name}.{ext}"))
                            .unwrap_or_else(|_| "\"export.bib\"".to_owned())
                    ),
                );
                Ok(res)
            }
            _ => unreachable!(),
        }
    })();

    Some(match result {
        Ok(r) => r,
        Err(e) => err_resp(e),
    })
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

// Parity tests ported from `core/test/bbt/{keys,http,rpc-methods}.test.ts` (shared fixtures first).
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "bbt_rpc_test_support.rs"]
mod test_support;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "bbt_rpc_keys_tests.rs"]
mod keys_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "bbt_rpc_http_tests.rs"]
mod http_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::collections::{add_items_to_collection, create_collection, CreateCollectionOptions};
    use zn_db::db::items::{create_item, CreateItemOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use std::cell::RefCell;

    struct MemFs(RefCell<HashMap<String, Vec<u8>>>);
    impl MemFs {
        fn new() -> Self {
            Self(RefCell::new(HashMap::new()))
        }
    }
    impl FsBackend for MemFs {
        fn read_bytes(&self, path: &str) -> CoreResult<Vec<u8>> {
            self.0
                .borrow()
                .get(path)
                .cloned()
                .ok_or_else(|| CoreError::Io("not found".into()))
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> CoreResult<()> {
            self.0.borrow_mut().insert(path.to_owned(), data.to_vec());
            Ok(())
        }
        fn exists(&self, path: &str) -> bool {
            self.0.borrow().contains_key(path)
        }
        fn remove_file(&self, path: &str) -> CoreResult<()> {
            self.0.borrow_mut().remove(path);
            Ok(())
        }
        fn create_dir_all(&self, _path: &str) -> CoreResult<()> {
            Ok(())
        }
        fn read_dir(&self, _path: &str) -> CoreResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn file_size(&self, path: &str) -> CoreResult<u64> {
            self.0
                .borrow()
                .get(path)
                .map(|b| b.len() as u64)
                .ok_or_else(|| CoreError::Io("not found".into()))
        }
    }

    struct TestHost {
        selected: Vec<String>,
        picker: Option<Vec<Pick>>,
    }
    impl BbtHost for TestHost {
        fn selected_item_keys(&mut self) -> Vec<String> {
            self.selected.clone()
        }
        fn has_picker(&self) -> bool {
            self.picker.is_some()
        }
        fn pick_interactively(
            &mut self,
            _format: &str,
            _params: &BTreeMap<String, String>,
        ) -> Option<Vec<Pick>> {
            self.picker.take()
        }
    }

    fn setup() -> (RusqliteBackend, String) {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Deep learning for radiology",
                "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
                "date": "2020-05-01",
                "tags": [{ "tag": "ml" }]
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions {
                key: Some("AAAAAAA1".into()),
                now_iso: Some("2024-01-01T00:00:00Z".into()),
            },
        )
        .unwrap();
        create_item(
            &db,
            json!({
                "itemType": "book",
                "title": "Surgical anatomy",
                "creators": [{ "creatorType": "author", "firstName": "Cara", "lastName": "Brown" }],
                "date": "2018",
                "citationKey": "brown-anatomy"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions {
                key: Some("BBBBBBB2".into()),
                now_iso: Some("2024-01-02T00:00:00Z".into()),
            },
        )
        .unwrap();
        create_item(
            &db,
            json!({ "itemType": "note", "note": "<p>my note</p>", "parentItem": "AAAAAAA1" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("NOTE0001".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let coll = create_collection(
            &db,
            "Thesis",
            None,
            None,
            CreateCollectionOptions::default(),
        )
        .unwrap();
        add_items_to_collection(&db, &coll.key, &["AAAAAAA1".to_owned()]).unwrap();
        ensure_keys(&db, &["AAAAAAA1".into(), "BBBBBBB2".into()]).unwrap();
        (db, coll.key)
    }

    fn call_bbt(
        db: &dyn SqlBackend,
        fs: &dyn FsBackend,
        host: &mut dyn BbtHost,
        method: &str,
        path_and_query: &str,
        body: Option<&[u8]>,
    ) -> ApiResponse {
        let (path, raw_q) = path_and_query
            .split_once('?')
            .map(|(p, q)| (p, Some(q)))
            .unwrap_or((path_and_query, None));
        let mut headers = BTreeMap::new();
        if body.is_some() {
            headers.insert("Content-Type".into(), "application/json".into());
        }
        let req = ApiRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: BTreeMap::new(),
            headers,
            body: body.map(|b| b.to_vec()),
        };
        handle_bbt_request(db, fs, host, &req, raw_q).unwrap()
    }

    #[test]
    fn cayw_probe_formats_selected_and_browser_reject() {
        let (db, _) = setup();
        let fs = MemFs::new();
        let mut host = TestHost {
            selected: vec!["AAAAAAA1".into()],
            picker: None,
        };
        let key_a = get_key_infos(&db, &["AAAAAAA1".into()]).unwrap()["AAAAAAA1"]
            .as_ref()
            .unwrap()
            .key
            .clone();

        assert_eq!(
            String::from_utf8(call_bbt(&db, &fs, &mut host, "GET", "/better-bibtex/cayw?probe", None).body).unwrap(),
            "ready"
        );
        assert_eq!(
            String::from_utf8(
                call_bbt(
                    &db,
                    &fs,
                    &mut host,
                    "GET",
                    &format!("/better-bibtex/cayw?items={key_a},brown-anatomy&format=pandoc&brackets=1"),
                    None
                )
                .body
            )
            .unwrap(),
            format!("[@{key_a}; @brown-anatomy]")
        );
        assert_eq!(
            String::from_utf8(
                call_bbt(
                    &db,
                    &fs,
                    &mut host,
                    "GET",
                    "/better-bibtex/cayw?selected=1&format=pandoc&brackets=1",
                    None
                )
                .body
            )
            .unwrap(),
            format!("[@{key_a}]")
        );
        // Browser origin refused
        let mut req = ApiRequest {
            method: "GET".into(),
            path: "/better-bibtex/cayw".into(),
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: None,
        };
        req.headers.insert("Origin".into(), "https://evil.example".into());
        assert_eq!(
            handle_bbt_request(&db, &fs, &mut host, &req, Some("probe"))
                .unwrap()
                .status,
            403
        );
    }

    #[test]
    fn json_rpc_methods_aliases_and_scan_aux() {
        let (db, _) = setup();
        let fs = MemFs::new();
        let mut host = TestHost {
            selected: vec!["BBBBBBB2".into()],
            picker: None,
        };
        let key_a = get_key_infos(&db, &["AAAAAAA1".into()]).unwrap()["AAAAAAA1"]
            .as_ref()
            .unwrap()
            .key
            .clone();

        let rpc = |host: &mut TestHost, m: &str, p: Value| -> Value {
            let body = serde_json::to_vec(&json!({ "jsonrpc": "2.0", "method": m, "params": p, "id": 7 })).unwrap();
            let res = call_bbt(&db, &fs, host, "POST", "/better-bibtex/json-rpc", Some(&body));
            serde_json::from_slice(&res.body).unwrap()
        };

        assert_eq!(rpc(&mut host, "api.ready", json!([]) )["result"]["zotero"], "7.0.0");
        assert_eq!(
            rpc(&mut host, "user.groups", json!([true]))["result"][0]["collections"][0]["name"],
            "Thesis"
        );
        assert_eq!(
            rpc(&mut host, "item.search", json!(["radiology"]))["result"][0]["citekey"],
            key_a
        );
        assert_eq!(
            rpc(&mut host, "items.search", json!({ "terms": "brown-anat" }))["result"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            rpc(&mut host, "item.citationkey", json!(["selected"]))["result"]["BBBBBBB2"],
            "brown-anatomy"
        );
        assert_eq!(
            rpc(&mut host, "constructor", json!([]))["error"]["code"],
            METHOD_NOT_FOUND
        );

        let exp = rpc(&mut host, "item.export", json!([[key_a], "Better BibLaTeX"]));
        assert!(exp["result"]
            .as_str()
            .unwrap()
            .contains(&format!("@article{{{key_a},")));

        // scanAUX
        fs.write_bytes(
            "/tmp/t.aux",
            format!("\\citation{{{key_a},brown-anatomy}}\n\\citation{{missing}}\n").as_bytes(),
        )
        .unwrap();
        let aux_res = rpc(&mut host, "collection.scanAUX", json!(["/My Library/Papers/Ch1", "/tmp/t.aux"]));
        assert_eq!(aux_res["result"]["libraryID"], 1);
        let ck = aux_res["result"]["key"].as_str().unwrap();
        let cnt = db
            .query_rows(
                "SELECT count(*) AS n FROM collection_items WHERE collection_key = ?",
                &[SqlValue::Text(ck.to_owned())],
            )
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(cnt, 2);
    }

    #[test]
    fn pull_exports_library_collection_and_item() {
        let (db, coll_key) = setup();
        let fs = MemFs::new();
        let mut host = TestHost {
            selected: vec!["BBBBBBB2".into()],
            picker: None,
        };
        let key_a = get_key_infos(&db, &["AAAAAAA1".into()]).unwrap()["AAAAAAA1"]
            .as_ref()
            .unwrap()
            .key
            .clone();

        let lib_bib = String::from_utf8(
            call_bbt(
                &db,
                &fs,
                &mut host,
                "GET",
                "/better-bibtex/export/library?/0/library.biblatex",
                None,
            )
            .body,
        )
        .unwrap();
        assert!(lib_bib.contains(&format!("@article{{{key_a},")));
        assert!(lib_bib.contains("@book{brown-anatomy,"));

        let col_bib = String::from_utf8(
            call_bbt(
                &db,
                &fs,
                &mut host,
                "GET",
                &format!("/better-bibtex/export/collection?/0/{coll_key}.biblatex"),
                None,
            )
            .body,
        )
        .unwrap();
        assert!(col_bib.contains(&format!("@article{{{key_a},")));
        assert!(!col_bib.contains("brown-anatomy"));

        let pandoc = call_bbt(
            &db,
            &fs,
            &mut host,
            "GET",
            &format!("/better-bibtex/export/item?libraryID=1&citationKeys={key_a},missing&translator=json&pandocFilterData=true"),
            None,
        );
        let pv: Value = serde_json::from_slice(&pandoc.body).unwrap();
        assert_eq!(pv["errors"]["missing"], "not found");
        assert_eq!(pv["items"][&key_a]["title"], "Deep learning for radiology");
        assert_eq!(pv["zotero"][&key_a]["itemID"], "AAAAAAA1");
    }

    #[test]
    fn refresh_keys_with_progress_avoids_collisions_preserves_pins_and_syncs_quick_search() {
        let (db, _) = setup();
        // Add a second unpinned Smith 2020 article and a pinned item whose key collides
        // case-insensitively with `auth.lower + year` ("smith2020").
        create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Another radiology paper",
                "creators": [{ "creatorType": "author", "firstName": "Ann", "lastName": "Smith" }],
                "date": "2020-06-01"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions {
                key: Some("CCCCCCC3".into()),
                now_iso: Some("2024-01-03T00:00:00Z".into()),
            },
        )
        .unwrap();
        create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Pinned collision paper",
                "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
                "date": "2021",
                "citationKey": "Smith2020"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions {
                key: Some("DDDDDDD4".into()),
                now_iso: Some("2024-01-04T00:00:00Z".into()),
            },
        )
        .unwrap();

        // Switch formula to `auth.lower + year` so AAAAAAA1 & CCCCCCC3 collide with pinned `Smith2020`.
        db.execute(
            "INSERT INTO bbt_settings(name, value) VALUES('citekeyFormat', '\"auth.lower + year\"')
             ON CONFLICT(name) DO UPDATE SET value = excluded.value",
            &[],
        )
        .unwrap();

        let mut progress = Vec::new();
        let visited = refresh_keys_with_progress(&db, None, |done, total| {
            progress.push((done, total));
        })
        .unwrap();
        // 4 regular items (AAAAAAA1, BBBBBBB2, CCCCCCC3, DDDDDDD4); NOTE0001 is excluded.
        assert_eq!(visited, 4);
        assert_eq!(progress.first().copied(), Some((0, 4)));
        assert_eq!(progress.last().copied(), Some((4, 4)));

        let infos = get_key_infos(
            &db,
            &[
                "AAAAAAA1".into(),
                "BBBBBBB2".into(),
                "CCCCCCC3".into(),
                "DDDDDDD4".into(),
                "NOTE0001".into(),
            ],
        )
        .unwrap();
        assert_eq!(infos["BBBBBBB2"], Some(KeyInfo { key: "brown-anatomy".into(), pinned: true }));
        assert_eq!(infos["DDDDDDD4"], Some(KeyInfo { key: "Smith2020".into(), pinned: true }));
        assert_eq!(infos["AAAAAAA1"], Some(KeyInfo { key: "smith2020a".into(), pinned: false }));
        assert_eq!(infos["CCCCCCC3"], Some(KeyInfo { key: "smith2020b".into(), pinned: false }));
        assert_eq!(infos["NOTE0001"], None);

        // quick_search FTS5 index reflects the refreshed citation keys and triggers were restored.
        let hits = db
            .query_rows(
                "SELECT count(*) AS n FROM quick_search WHERE quick_search MATCH '\"smith2020b\"'",
                &[],
            )
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(hits, 1);
        let old_hits = db
            .query_rows(
                "SELECT count(*) AS n FROM quick_search WHERE quick_search MATCH '\"smithDeepLearningRadiology2020\"'",
                &[],
            )
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(old_hits, 0);
        let trigger_count = db
            .query_rows(
                "SELECT count(*) AS n FROM sqlite_master
                 WHERE type = 'trigger' AND name IN ('quick_search_bbt_ai', 'quick_search_bbt_au', 'quick_search_bbt_ad')",
                &[],
            )
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(trigger_count, 3);
    }
}

#[cfg(test)]
mod export_target_dotdot_tests {
    use super::check_export_target;

    #[test]
    fn rejects_dotdot_segments() {
        assert!(check_export_target("/tmp/../etc/out.bib").is_err());
        assert!(check_export_target(r"C:\a\..\b\out.bib").is_err());
        assert!(check_export_target("/tmp/out.bib").is_ok());
    }
    #[test]
    fn refuses_system_startup_and_network_export_targets() {
        for path in [
            r"C:\Windows\System32\refs.bib",
            r"C:\Program Files\Zinc\refs.bib",
            "/etc/refs.bib",
            "/usr/share/refs.bib",
            "/home/me/.ssh/refs.bib",
            "/home/me/.gnupg/refs.bib",
            "/home/me/.config/autostart/refs.bib",
        ] {
            assert!(check_export_target(path).is_err(), "{path}");
        }
        assert!(check_export_target("/etcetera/refs.bib").is_ok());
        assert!(check_export_target(
            r"C:\Users\Ada\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\refs.bib"
        )
        .is_err());
        assert!(check_export_target(r"\\server\share\refs.bib").is_err());
    }
}
