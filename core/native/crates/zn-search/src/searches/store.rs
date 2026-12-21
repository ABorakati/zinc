//! Saved search persistence (table created lazily from `zn-db/schema/searches.sql`).
//!
//! Exact Rust port of `core/src/searches/store.ts`.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use zn_base::error::{CoreError, CoreResult};
use crate::searches::eval::{
    compile_search, js_trim, normalize_conditions, normalize_options,
};
use crate::searches::types::{SavedSearch, SearchCondition, SearchDefinition, SearchOptions};
use zn_base::traits::{Clock, SqlBackend, SqlValue};

const SEARCHES_SCHEMA_SQL: &str = include_str!("../../../zn-db/schema/searches.sql");
const KEY_CHARS: &[u8] = b"23456789ABCDEFGHIJKLMNPQRSTUVWXYZ";
static KEY_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

#[cfg(not(target_arch = "wasm32"))]
impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        crate::searches::eval::system_now_ms()
    }

    fn now_iso(&self) -> String {
        crate::searches::eval::format_iso_utc_secs(self.now_ms())
    }
}

/// Creates `saved_searches` and the search indexes on first use of a database.
pub fn ensure_search_schema(db: &dyn SqlBackend) -> CoreResult<()> {
    let rows = db.query_rows(
        "SELECT count(*) AS n FROM sqlite_master WHERE name IN ('saved_searches', 'items_modified', 'items_children', 'attachments_content_type')",
        &[],
    )?;
    let n = rows.first().and_then(|r| r.get_i64("n")).unwrap_or(0);
    if n < 4 {
        db.execute_batch(SEARCHES_SCHEMA_SQL)?;
    }
    Ok(())
}

fn parse_json_or_null(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

fn normalize_conditions_safe(input: &Value) -> Vec<SearchCondition> {
    normalize_conditions(input).unwrap_or_default()
}

fn to_saved(
    key: String,
    name: String,
    conditions_json: &str,
    options_json: &str,
    date_modified: String,
) -> SavedSearch {
    let cond_val = parse_json_or_null(conditions_json);
    let opts_val = parse_json_or_null(options_json);
    let conditions = normalize_conditions_safe(&cond_val);
    let options = normalize_options(&opts_val).unwrap_or(SearchOptions::default());
    SavedSearch {
        key,
        name,
        conditions,
        options,
        date_modified,
    }
}

fn clean_name(name: Option<&Value>) -> CoreResult<String> {
    let Some(Value::String(raw)) = name else {
        return Err(CoreError::http(400, "name is required"));
    };
    let n = js_trim(raw);
    if n.is_empty() {
        return Err(CoreError::http(400, "name is required"));
    }
    if n.chars().count() > 200 {
        return Err(CoreError::http(400, "name too long"));
    }
    Ok(n.to_owned())
}

fn clean_definition(
    db: &dyn SqlBackend,
    conditions: &Value,
    options: &Value,
    now_ms: i64,
) -> CoreResult<SearchDefinition> {
    let conds: Vec<SearchCondition> = normalize_conditions(conditions)?
        .into_iter()
        .filter(|c| c.operator.is_valueless() || !c.value.is_empty())
        .collect();
    if conds.is_empty() {
        return Err(CoreError::http(
            400,
            "at least one condition with a value is required",
        ));
    }
    let opts = normalize_options(options)?;
    let def = SearchDefinition {
        conditions: conds,
        options: opts,
    };
    compile_search(db, &def, now_ms)?;
    Ok(def)
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn generate_key(seed_hint: u64) -> String {
    let seq = KEY_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut state = splitmix64(seed_hint ^ seq.wrapping_mul(0x517C_C1B7_2722_0A95));
    let mut out = String::with_capacity(8);
    for _ in 0..8 {
        state = splitmix64(state);
        let idx = (state as usize) % KEY_CHARS.len();
        out.push(KEY_CHARS[idx] as char);
    }
    out
}

pub fn list_saved_searches(db: &dyn SqlBackend) -> CoreResult<Vec<SavedSearch>> {
    ensure_search_schema(db)?;
    let rows = db.query_rows(
        "SELECT key, name, conditions, options, date_modified FROM saved_searches ORDER BY name COLLATE NOCASE, key",
        &[],
    )?;
    Ok(rows
        .into_iter()
        .map(|r| {
            to_saved(
                r.get_str("key").unwrap_or("").to_owned(),
                r.get_str("name").unwrap_or("").to_owned(),
                r.get_str("conditions").unwrap_or("[]"),
                r.get_str("options").unwrap_or("{}"),
                r.get_str("date_modified").unwrap_or("").to_owned(),
            )
        })
        .collect())
}

pub fn get_saved_search(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<SavedSearch>> {
    ensure_search_schema(db)?;
    let rows = db.query_rows(
        "SELECT key, name, conditions, options, date_modified FROM saved_searches WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(rows.into_iter().next().map(|r| {
        to_saved(
            r.get_str("key").unwrap_or("").to_owned(),
            r.get_str("name").unwrap_or("").to_owned(),
            r.get_str("conditions").unwrap_or("[]"),
            r.get_str("options").unwrap_or("{}"),
            r.get_str("date_modified").unwrap_or("").to_owned(),
        )
    }))
}

fn key_exists(db: &dyn SqlBackend, key: &str) -> CoreResult<bool> {
    let rows = db.query_rows(
        "SELECT 1 FROM saved_searches WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(!rows.is_empty())
}

pub fn create_saved_search(
    db: &dyn SqlBackend,
    input: &Value,
    clock: &dyn Clock,
) -> CoreResult<SavedSearch> {
    ensure_search_schema(db)?;
    let name = clean_name(input.get("name"))?;
    let conditions_val = input.get("conditions").unwrap_or(&Value::Null);
    let options_val = input.get("options").unwrap_or(&Value::Null);
    let def = clean_definition(db, conditions_val, options_val, clock.now_ms())?;

    let key = match input.get("key") {
        None | Some(Value::Null) => {
            let mut seed = (clock.now_ms() as u64).rotate_left(13);
            for b in name.bytes() {
                seed = seed.wrapping_mul(131).wrapping_add(u64::from(b));
            }
            let mut k = generate_key(seed);
            while key_exists(db, &k)? {
                seed = seed.wrapping_add(1);
                k = generate_key(seed);
            }
            k
        }
        Some(Value::String(k))
            if k.len() == 8 && k.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            if key_exists(db, k)? {
                return Err(CoreError::http(
                    409,
                    format!("saved search key already used: {k}"),
                ));
            }
            k.clone()
        }
        Some(_) => return Err(CoreError::http(400, "key must be 8 letters or digits")),
    };

    let conds_json = serde_json::to_string(&def.conditions)?;
    let opts_json = serde_json::to_string(&def.options)?;
    db.execute(
        "INSERT INTO saved_searches(key, name, conditions, options, date_modified) VALUES(?, ?, ?, ?, ?)",
        &[
            SqlValue::Text(key.clone()),
            SqlValue::Text(name),
            SqlValue::Text(conds_json),
            SqlValue::Text(opts_json),
            SqlValue::Text(clock.now_iso()),
        ],
    )?;

    get_saved_search(db, &key)?
        .ok_or_else(|| CoreError::Sql("failed to reload newly created saved search".to_owned()))
}

pub fn update_saved_search(
    db: &dyn SqlBackend,
    key: &str,
    patch: &Value,
    clock: &dyn Clock,
) -> CoreResult<SavedSearch> {
    let cur = get_saved_search(db, key)?
        .ok_or_else(|| CoreError::http(404, "saved search not found"))?;
    let name = match patch.get("name") {
        Some(v) => clean_name(Some(v))?,
        None => cur.name,
    };
    let def = if patch.get("conditions").is_some() || patch.get("options").is_some() {
        let cur_conds;
        let conds_val = match patch.get("conditions") {
            Some(v) => v,
            None => {
                cur_conds = serde_json::to_value(&cur.conditions)?;
                &cur_conds
            }
        };
        let cur_opts;
        let opts_val = match patch.get("options") {
            Some(v) => v,
            None => {
                cur_opts = serde_json::to_value(cur.options)?;
                &cur_opts
            }
        };
        clean_definition(db, conds_val, opts_val, clock.now_ms())?
    } else {
        SearchDefinition {
            conditions: cur.conditions,
            options: cur.options,
        }
    };

    let conds_json = serde_json::to_string(&def.conditions)?;
    let opts_json = serde_json::to_string(&def.options)?;
    db.execute(
        "UPDATE saved_searches SET name = ?, conditions = ?, options = ?, date_modified = ? WHERE key = ?",
        &[
            SqlValue::Text(name),
            SqlValue::Text(conds_json),
            SqlValue::Text(opts_json),
            SqlValue::Text(clock.now_iso()),
            SqlValue::Text(key.to_owned()),
        ],
    )?;

    get_saved_search(db, key)?
        .ok_or_else(|| CoreError::http(404, "saved search not found"))
}

pub fn delete_saved_search(db: &dyn SqlBackend, key: &str) -> CoreResult<()> {
    ensure_search_schema(db)?;
    if get_saved_search(db, key)?.is_none() {
        return Err(CoreError::http(404, "saved search not found"));
    }
    db.execute(
        "DELETE FROM saved_searches WHERE key = ?",
        &[SqlValue::Text(key.to_owned())],
    )?;
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use crate::searches::eval::read_zotero_saved_searches;
    use crate::searches::types::{MatchMode, Operator};
    use serde_json::json;

    struct FixedClock(i64, &'static str);
    impl Clock for FixedClock {
        fn now_ms(&self) -> i64 {
            self.0
        }
        fn now_iso(&self) -> String {
            self.1.to_owned()
        }
    }

    fn http_status(err: &CoreError) -> Option<u16> {
        match err {
            CoreError::Http { status, .. } => Some(*status),
            _ => None,
        }
    }

    #[test]
    fn saved_search_crud_and_validation() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let clock = FixedClock(1_712_000_000_000, "2024-04-01T19:33:20Z");

        let created = create_saved_search(
            &db,
            &json!({
                "name": "  Imaging  ",
                "conditions": [{ "field": "tag", "operator": "is", "value": "imaging" }],
                "options": { "match": "all" },
            }),
            &clock,
        )
        .unwrap();
        assert_eq!(created.key.len(), 8);
        assert!(created.key.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_eq!(created.name, "Imaging");
        assert_eq!(created.options.match_mode, MatchMode::All);
        assert_eq!(created.date_modified, "2024-04-01T19:33:20Z");

        let list = list_saved_searches(&db).unwrap();
        assert!(list.iter().any(|s| s.key == created.key));

        let loaded = get_saved_search(&db, &created.key).unwrap().unwrap();
        assert_eq!(
            loaded.conditions,
            vec![SearchCondition {
                field: "tag".to_owned(),
                operator: Operator::Is,
                value: "imaging".to_owned(),
            }]
        );

        let patched1 = update_saved_search(
            &db,
            &created.key,
            &json!({ "name": "Imaging 2" }),
            &clock,
        )
        .unwrap();
        assert_eq!(patched1.name, "Imaging 2");

        let patched2 = update_saved_search(
            &db,
            &created.key,
            &json!({
                "conditions": [{ "field": "year", "operator": "is", "value": "2018" }],
                "options": { "includeTrash": true },
            }),
            &clock,
        )
        .unwrap();
        assert_eq!(patched2.conditions[0].field, "year");
        assert!(patched2.options.include_trash);
        assert_eq!(patched2.name, "Imaging 2");

        // explicit key & conflict
        let explicit = create_saved_search(
            &db,
            &json!({
                "key": "ABCD2345",
                "name": "Explicit",
                "conditions": [{ "field": "tag", "operator": "is", "value": "x" }],
            }),
            &clock,
        )
        .unwrap();
        assert_eq!(explicit.key, "ABCD2345");
        let conflict = create_saved_search(
            &db,
            &json!({
                "key": "ABCD2345",
                "name": "Explicit 2",
                "conditions": [{ "field": "tag", "operator": "is", "value": "x" }],
            }),
            &clock,
        )
        .unwrap_err();
        assert_eq!(http_status(&conflict), Some(409));

        delete_saved_search(&db, &created.key).unwrap();
        assert!(get_saved_search(&db, &created.key).unwrap().is_none());
        assert_eq!(
            http_status(&delete_saved_search(&db, &created.key).unwrap_err()),
            Some(404)
        );
        assert_eq!(
            http_status(
                &update_saved_search(&db, "NOSUCHKY", &json!({ "name": "n" }), &clock).unwrap_err()
            ),
            Some(404)
        );

        // validation 400s
        let bad_bodies = [
            json!({ "name": "", "conditions": [{ "field": "tag", "operator": "is", "value": "x" }] }),
            json!({ "name": "x", "conditions": [] }),
            json!({ "name": "x", "conditions": [{ "field": "tag", "operator": "is", "value": "" }] }),
            json!({ "name": "x", "conditions": [{ "field": "nope", "operator": "is", "value": "x" }] }),
            json!({ "name": "x", "conditions": [{ "field": "date", "operator": "is", "value": "garbage" }] }),
            json!({ "name": "x", "conditions": [{ "field": "tag", "operator": "is", "value": "x" }], "options": { "match": "some" } }),
            json!({ "name": "x", "conditions": "tag" }),
            json!({ "name": "x", "key": "bad", "conditions": [{ "field": "tag", "operator": "is", "value": "x" }] }),
        ];
        for body in bad_bodies {
            let err = create_saved_search(&db, &body, &clock).unwrap_err();
            assert_eq!(http_status(&err), Some(400), "body={body}");
        }
    }

    #[test]
    fn imports_zotero_saved_searches_into_store() {
        let z = RusqliteBackend::open_in_memory().unwrap();
        z.execute_batch(
            "CREATE TABLE savedSearches (savedSearchID INTEGER PRIMARY KEY, savedSearchName TEXT); \
             CREATE TABLE savedSearchConditions (savedSearchID INT, searchConditionID INT, condition TEXT, operator TEXT, value TEXT); \
             INSERT INTO savedSearches VALUES (1, 'Zebras'), (2, 'Empty'); \
             INSERT INTO savedSearchConditions VALUES (1, 1, 'title', 'contains', 'zebra'), (1, 2, 'creator', 'is', 'Lee'), (2, 1, 'libraryID', 'is', '1');",
        )
        .unwrap();
        let found = read_zotero_saved_searches(&z).unwrap();

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let clock = SystemClock;
        for f in found.into_iter().filter(|x| !x.conditions.is_empty()) {
            create_saved_search(
                &db,
                &json!({
                    "name": f.name,
                    "conditions": f.conditions,
                    "options": f.options,
                }),
                &clock,
            )
            .unwrap();
        }
        let saved = list_saved_searches(&db).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "Zebras");
        assert_eq!(saved[0].conditions.len(), 2);
    }
}

