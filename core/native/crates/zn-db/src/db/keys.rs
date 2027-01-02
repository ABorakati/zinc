//! Key generation, UTC ISO timestamps, and derived item columns (`core/src/db.ts`).

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlRow, SqlValue};
use zn_base::types::Creator;
use zn_base::util::venue::venue_of;

pub const KEY_CHARS: &[u8] = b"23456789ABCDEFGHIJKLMNPQRSTUVWXYZ";

static RNG_STATE: AtomicU64 = AtomicU64::new(0);

fn next_u64() -> u64 {
    if RNG_STATE.load(Ordering::Relaxed) == 0 {
        let mut seed = (&RNG_STATE as *const AtomicU64 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            seed ^= nanos ^ ((std::process::id() as u64) << 32);
        }
        if seed == 0 {
            seed = 0x517c_c1b7_2722_0a95;
        }
        let _ = RNG_STATE.compare_exchange(0, seed, Ordering::Relaxed, Ordering::Relaxed);
    }
    let counter = RNG_STATE.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    let mut z = counter.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Generate an 8-character Zotero item/collection key from `KEY_CHARS`.
pub fn generate_key() -> String {
    let bytes = next_u64().to_le_bytes();
    let mut out = String::with_capacity(8);
    for b in bytes {
        out.push(KEY_CHARS[(b as usize) % KEY_CHARS.len()] as char);
    }
    out
}

/// Format Unix epoch seconds as `YYYY-MM-DDTHH:MM:SSZ` (matching JS `new Date().toISOString().replace(/\.\d{3}Z$/, "Z")`).
pub fn format_iso_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Current UTC timestamp as `YYYY-MM-DDTHH:MM:SSZ`.
#[cfg(not(target_arch = "wasm32"))]
pub fn now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_iso_utc(secs)
}

/// Portable timestamp resolver: uses `now_override` when supplied, `SystemTime` on native,
/// or SQLite `strftime` on `wasm32`.
pub fn resolve_now_iso(db: &dyn SqlBackend, now_override: Option<&str>) -> String {
    if let Some(s) = now_override {
        return s.to_owned();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = db;
        now_iso()
    }
    #[cfg(target_arch = "wasm32")]
    {
        db.query_rows("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now') AS ts", &[])
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_str("ts")).map(str::to_owned))
            .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
    }
}

/// Run `f` inside a SQLite `BEGIN IMMEDIATE` / `COMMIT` / `ROLLBACK` transaction.
pub fn in_tx<T>(db: &dyn SqlBackend, f: impl FnOnce() -> CoreResult<T>) -> CoreResult<T> {
    db.begin_transaction()?;
    match f() {
        Ok(v) => {
            db.commit()?;
            Ok(v)
        }
        Err(e) => {
            let _ = db.rollback();
            Err(e)
        }
    }
}

/// Passes every call on except the start and the end of a transaction. Inside an [`in_tx`] of the caller, functions
/// that open their own transaction can then run as parts of that one.
pub struct NoTxDb<'a>(pub &'a dyn SqlBackend);

impl SqlBackend for NoTxDb<'_> {
    fn query_rows(&self, sql: &str, params: &[SqlValue]) -> CoreResult<Vec<SqlRow>> {
        self.0.query_rows(sql, params)
    }
    fn execute(&self, sql: &str, params: &[SqlValue]) -> CoreResult<usize> {
        self.0.execute(sql, params)
    }
    fn execute_batch(&self, sql: &str) -> CoreResult<()> {
        self.0.execute_batch(sql)
    }
    fn last_insert_rowid(&self) -> CoreResult<i64> {
        self.0.last_insert_rowid()
    }
    fn begin_transaction(&self) -> CoreResult<()> {
        Ok(())
    }
    fn commit(&self) -> CoreResult<()> {
        Ok(())
    }
    fn rollback(&self) -> CoreResult<()> {
        Ok(())
    }
}

pub fn is_valid_key(k: &str) -> bool {
    k.len() == 8 && k.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn creator_name_parts(last: Option<&str>, name: Option<&str>, first: Option<&str>) -> String {
    let pick = last
        .filter(|s| !s.is_empty())
        .or_else(|| name.filter(|s| !s.is_empty()))
        .or_else(|| first.filter(|s| !s.is_empty()))
        .unwrap_or("");
    pick.trim().to_owned()
}

/// Format `"Smith"`, `"Smith and Jones"`, or `"Smith et al."` matching `creatorsSummary` in `core/src/db.ts`.
pub fn creators_summary(creators: Option<&[Creator]>) -> String {
    let Some(creators) = creators else {
        return String::new();
    };
    if creators.is_empty() {
        return String::new();
    }
    let has_author = creators.iter().any(|c| c.creator_type == "author");
    let names: Vec<String> = creators
        .iter()
        .filter(|c| !has_author || c.creator_type == "author")
        .map(|c| creator_name_parts(c.last_name.as_deref(), c.name.as_deref(), c.first_name.as_deref()))
        .filter(|s| !s.is_empty())
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        _ => format!("{} et al.", names[0]),
    }
}

/// `creators_summary` directly over a JSON `creators` field value.
pub fn creators_summary_value(creators: Option<&Value>) -> String {
    let Some(Value::Array(arr)) = creators else {
        return String::new();
    };
    if arr.is_empty() {
        return String::new();
    }
    let has_author = arr
        .iter()
        .any(|v| v.get("creatorType").and_then(Value::as_str) == Some("author"));
    let names: Vec<String> = arr
        .iter()
        .filter(|v| !has_author || v.get("creatorType").and_then(Value::as_str) == Some("author"))
        .map(|v| {
            creator_name_parts(
                v.get("lastName").and_then(Value::as_str),
                v.get("name").and_then(Value::as_str),
                v.get("firstName").and_then(Value::as_str),
            )
        })
        .filter(|s| !s.is_empty())
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        _ => format!("{} et al.", names[0]),
    }
}

/// Extract the first standalone 4-digit year (`/(?<!\d)(\d{4})(?!\d)/`), or `None`.
pub fn parse_year(date: Option<&str>) -> Option<i64> {
    let s = date?;
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i - start == 4 {
                if let Ok(year) = s[start..i].parse::<i64>() {
                    return Some(year);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

pub fn parse_year_value(date: Option<&Value>) -> Option<i64> {
    parse_year(date.and_then(Value::as_str))
}

/// Strip HTML tags (`<[^>]*>`), `&nbsp;`, `&amp;`, and collapse whitespace (matching `stripHtmlBasic` in `db.ts`).
pub fn strip_html_basic(html: &str) -> String {
    let mut no_tags = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        no_tags.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find('>') {
            no_tags.push(' ');
            rest = &after_open[close + 1..];
        } else {
            no_tags.push('<');
            rest = after_open;
        }
    }
    no_tags.push_str(rest);

    let replaced = no_tags.replace("&nbsp;", " ").replace("&amp;", "&");
    let mut out = String::with_capacity(replaced.len());
    let mut prev_space = false;
    for ch in replaced.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedColumns {
    pub title: String,
    pub creators_summary: String,
    pub year: Option<i64>,
    pub publication: Option<String>,
}

/// Derive searchable/indexed columns from a Zotero item `data` JSON object.
pub fn derive_columns(data: &Map<String, Value>) -> DerivedColumns {
    let item_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    let mut title = data
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if title.is_empty() && item_type == "note" {
        if let Some(note) = data.get("note").and_then(Value::as_str) {
            title = strip_html_basic(note).chars().take(120).collect();
        }
    }
    let date_field = zn_base::schema::field_for(item_type, "date").unwrap_or("date");
    let date_val = data.get(date_field).or_else(|| data.get("date"));
    DerivedColumns {
        title,
        creators_summary: creators_summary_value(data.get("creators")),
        year: parse_year_value(date_val),
        publication: venue_of(data, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashSet;

    #[test]
    fn key_generation_format_and_uniqueness() {
        let mut seen = HashSet::new();
        for _ in 0..200 {
            let k = generate_key();
            assert_eq!(k.len(), 8);
            assert!(k.bytes().all(|b| KEY_CHARS.contains(&b)));
            assert!(seen.insert(k));
        }
    }

    #[test]
    fn iso_formatting_matches_utc() {
        assert_eq!(format_iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_iso_utc(1_704_067_200), "2024-01-01T00:00:00Z");
        assert_eq!(format_iso_utc(1_709_251_205), "2024-03-01T00:00:05Z");
        #[cfg(not(target_arch = "wasm32"))]
        {
            let iso = now_iso();
            assert_eq!(iso.len(), 20);
            assert!(iso.ends_with('Z'));
        }
    }

    #[test]
    fn parse_year_matches_js_regex() {
        assert_eq!(parse_year(Some("2020-05-01")), Some(2020));
        assert_eq!(parse_year(Some("March 2022")), Some(2022));
        assert_eq!(parse_year(Some("2018")), Some(2018));
        assert_eq!(parse_year(Some("12345")), None);
        assert_eq!(parse_year(Some("999")), None);
        assert_eq!(parse_year(Some("no year")), None);
        assert_eq!(parse_year(Some("2020-12-31 and 2021")), Some(2020));
        assert_eq!(parse_year(Some("café 2023")), Some(2023));
        assert_eq!(parse_year(None), None);
    }

    #[test]
    fn creators_summary_and_derive_columns() {
        let empty: Vec<Creator> = vec![];
        assert_eq!(creators_summary(Some(&empty)), "");
        assert_eq!(
            creators_summary(Some(&[Creator {
                creator_type: "author".into(),
                first_name: Some("Ann".into()),
                last_name: Some("Smith".into()),
                name: None,
            }])),
            "Smith"
        );
        assert_eq!(
            creators_summary(Some(&[
                Creator {
                    creator_type: "editor".into(),
                    first_name: Some("Ed".into()),
                    last_name: Some("Zane".into()),
                    name: None,
                },
                Creator {
                    creator_type: "author".into(),
                    first_name: Some("Ann".into()),
                    last_name: Some("Smith".into()),
                    name: None,
                },
            ])),
            "Smith"
        );
        assert_eq!(
            creators_summary(Some(&[
                Creator {
                    creator_type: "author".into(),
                    first_name: None,
                    last_name: Some("Smith".into()),
                    name: None,
                },
                Creator {
                    creator_type: "author".into(),
                    first_name: None,
                    last_name: Some("Jones".into()),
                    name: None,
                },
            ])),
            "Smith and Jones"
        );
        assert_eq!(
            creators_summary(Some(&[
                Creator {
                    creator_type: "author".into(),
                    first_name: None,
                    last_name: Some("Lee".into()),
                    name: None,
                },
                Creator {
                    creator_type: "author".into(),
                    first_name: None,
                    last_name: Some("Kim".into()),
                    name: None,
                },
                Creator {
                    creator_type: "author".into(),
                    first_name: None,
                    last_name: Some("Park".into()),
                    name: None,
                },
            ])),
            "Lee et al."
        );

        let note_data = json!({
            "itemType": "note",
            "note": "<p>Great&nbsp;<b>transformer</b> paper &amp; notes</p>",
        });
        let cols = derive_columns(note_data.as_object().unwrap());
        assert_eq!(cols.title, "Great transformer paper & notes");

        // Multi-byte UTF-8 note truncation never panics
        let utf8_note = json!({
            "itemType": "note",
            "note": format!("<p>{}</p>", "é".repeat(150)),
        });
        let utf8_cols = derive_columns(utf8_note.as_object().unwrap());
        assert_eq!(utf8_cols.title.chars().count(), 120);

        // Schema date aliases (case, statute, patent) populate `year`.
        for (item_type, field, date, expected) in [
            ("case", "dateDecided", "May 17, 2016", Some(2016)),
            ("statute", "dateEnacted", "1998-07-01", Some(1998)),
            ("patent", "issueDate", "June 15, 2021", Some(2021)),
        ] {
            let item = json!({ "itemType": item_type, field: date });
            let cols = derive_columns(item.as_object().unwrap());
            assert_eq!(cols.year, expected, "{item_type}.{field}");
        }
    }
}
