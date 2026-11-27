//! Resolve cited item URIs whose keys were merged away via `dc:replaces` (`core/src/items-by-uri.ts`).

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use zn_base::error::CoreResult;
use zn_base::traits::{SqlBackend, SqlValue};

/// At most this many URIs are looked at per request (as the COM add-in).
pub const BY_URI_LIMIT: usize = 50;

fn parse_zotero_uri(uri: &str) -> Option<(&str, &str)> {
    let rest = uri
        .strip_prefix("https://")
        .or_else(|| uri.strip_prefix("http://"))?;
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let rest = rest.strip_prefix("zotero.org/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (scope, key) = rest.split_once("/items/")?;
    if key.is_empty() || key.len() > 32 || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    if let Some(u) = scope.strip_prefix("users/") {
        let id_part = u.strip_prefix("local/").unwrap_or(u);
        if id_part.is_empty()
            || !id_part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }
    } else if let Some(g) = scope.strip_prefix("groups/") {
        if g.is_empty() || !g.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    } else {
        return None;
    }
    Some((scope, key))
}

/// Every URI the same item can be cited by: as cited, as this library's local URI, and as the linked zotero.org account's.
pub fn identity_aliases(uri: &str, library_key: Option<&str>, user_id: Option<&str>) -> Vec<String> {
    let Some((scope, key)) = parse_zotero_uri(uri) else {
        return Vec::new();
    };
    let mut list = vec![format!("http://zotero.org/{scope}/items/{key}")];
    if scope.starts_with("users/") {
        if let Some(lk) = library_key.filter(|s| !s.is_empty()) {
            let u = format!("http://zotero.org/users/local/{lk}/items/{key}");
            if !list.contains(&u) {
                list.push(u);
            }
        }
        if let Some(uid) = user_id.filter(|s| !s.is_empty()) {
            let u = format!("http://zotero.org/users/{uid}/items/{key}");
            if !list.contains(&u) {
                list.push(u);
            }
        }
    }
    list
}

fn read_single_value(db: &dyn SqlBackend, sql: &str) -> Option<String> {
    db.query_rows(sql, &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.get_str("value")).map(str::to_owned))
}

fn user_id_of(db: &dyn SqlBackend, given: Option<&str>) -> CoreResult<Option<String>> {
    if let Some(s) = given {
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(Some(s.to_owned()));
        }
    }
    if let Some(linked) = read_single_value(db, "SELECT value FROM sync_state WHERE name = 'web_user_id'") {
        if !linked.is_empty() && linked.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(Some(linked));
        }
    }
    let rows = db.query_rows(
        "SELECT json_extract(data, '$.relations') AS r FROM items WHERE data LIKE '%zotero.org/users/%' LIMIT 400",
        &[],
    )?;
    let mut votes: HashMap<String, (usize, usize)> = HashMap::new();
    let mut order = 0usize;
    let needle = "zotero.org/users/";
    for row in rows {
        let Some(r) = row.get_str("r") else {
            continue;
        };
        let mut search = r;
        while let Some(pos) = search.find(needle) {
            let after = &search[pos + needle.len()..];
            let digits_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0 && after.as_bytes().get(digits_len) == Some(&b'/') {
                let uid = &after[..digits_len];
                let entry = votes.entry(uid.to_owned()).or_insert_with(|| {
                    let idx = order;
                    order += 1;
                    (0, idx)
                });
                entry.0 += 1;
                search = &after[digits_len..];
            } else {
                search = after;
            }
        }
    }
    Ok(votes
        .into_iter()
        .max_by(|(_, (c1, o1)), (_, (c2, o2))| c1.cmp(c2).then_with(|| o2.cmp(o1)))
        .map(|(uid, _)| uid))
}

/// LIKE pattern text for a literal string (`%`, `_`, and `\` escaped with `\`).
fn like_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Cited URI -> key of the live top-level item whose `dc:replaces` relation names it (or one of its aliases).
pub fn items_by_uri(
    db: &dyn SqlBackend,
    uris: &[String],
    user_id: Option<&str>,
) -> CoreResult<BTreeMap<String, String>> {
    let library_key = read_single_value(db, "SELECT value FROM meta WHERE name = 'library_key'");
    let uid = user_id_of(db, user_id)?;
    let mut out = BTreeMap::new();
    for u in uris.iter().take(BY_URI_LIMIT) {
        for alias in identity_aliases(u, library_key.as_deref(), uid.as_deref()) {
            // Closing quote ends the URI inside the relation's JSON, so a longer key cannot match.
            let pat = format!("%\"dc:replaces\":%{}\"%", like_literal(&alias));
            let rows = db.query_rows(
                "SELECT key FROM items WHERE deleted = 0 AND parent_key IS NULL AND data LIKE ? ESCAPE '\\' LIMIT 1",
                &[SqlValue::Text(pat)],
            )?;
            if let Some(key) = rows.first().and_then(|r| r.get_str("key")) {
                out.insert(u.clone(), key.to_owned());
                break;
            }
        }
    }
    Ok(out)
}

/// JSON-value wrapper for `items_by_uri` matching `itemsByUri(db, unknown, unknown)`.
pub fn items_by_uri_value(
    db: &dyn SqlBackend,
    uris: &Value,
    user_id: Option<&Value>,
) -> CoreResult<BTreeMap<String, String>> {
    let Some(arr) = uris.as_array() else {
        return Ok(BTreeMap::new());
    };
    let list: Vec<String> = arr
        .iter()
        .take(BY_URI_LIMIT)
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let uid = user_id.and_then(Value::as_str);
    items_by_uri(db, &list, uid)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn identity_aliases_cover_http_www_local_and_user() {
        assert_eq!(
            identity_aliases("https://www.zotero.org/users/12345/items/ABCD1234/", Some("LOCKEY11"), Some("99999")),
            vec![
                "http://zotero.org/users/12345/items/ABCD1234",
                "http://zotero.org/users/local/LOCKEY11/items/ABCD1234",
                "http://zotero.org/users/99999/items/ABCD1234",
            ]
        );
        assert_eq!(
            identity_aliases("https://zotero.org/groups/42/items/ABCD1234", Some("LOCKEY11"), Some("99999")),
            vec!["http://zotero.org/groups/42/items/ABCD1234"]
        );
        assert!(identity_aliases("https://example.com/users/1/items/ABCD1234", None, None).is_empty());
        assert!(identity_aliases("http://zotero.org/users/1/items/", None, None).is_empty());
    }

    #[test]
    fn items_by_uri_resolves_dc_replaces_and_ignores_prefix_collisions() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO meta(name, value) VALUES('library_key', 'LOCKEY11')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, data, date_added, date_modified, deleted)
             VALUES('KEEP0001', 'journalArticle', NULL, 'Merged', ?, '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z', 0)",
            &[SqlValue::Text(
                serde_json::json!({
                    "key": "KEEP0001",
                    "itemType": "journalArticle",
                    "relations": {
                        "dc:replaces": ["http://zotero.org/users/local/LOCKEY11/items/OLD12345"]
                    }
                })
                .to_string(),
            )],
        )
        .unwrap();

        let res = items_by_uri(
            &db,
            &[
                "https://www.zotero.org/users/999/items/OLD12345".into(),
                "https://www.zotero.org/users/999/items/OLD1234".into(),
                "not-a-uri".into(),
            ],
            None,
        )
        .unwrap();
        assert_eq!(
            res.get("https://www.zotero.org/users/999/items/OLD12345").map(String::as_str),
            Some("KEEP0001")
        );
        assert!(!res.contains_key("https://www.zotero.org/users/999/items/OLD1234"));
        assert!(!res.contains_key("not-a-uri"));
    }
}
