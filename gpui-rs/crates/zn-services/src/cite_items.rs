//! Finding the items the cite tools ask for, by item key or citation key. The citation keys are
//! the library's stored ones; one is made only for an item that has none (a read-only library).

use serde_json::{Map, Value};
use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_cite_runtime::generate_bbt_citekey;

use crate::bbt_service::fill_stored_citation_keys;

/// The item's citation key, filling in a generated one when it has none.
pub fn ensure_item_citekey(item: &mut Value) -> String {
    if let Some(existing) = item
        .get("citationKey")
        .or_else(|| item.get("citation_key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return existing.to_owned();
    }
    let generated = generate_bbt_citekey(item, None);
    if !generated.trim().is_empty()
        && let Some(obj) = item.as_object_mut()
    {
        obj.insert("citationKey".to_owned(), Value::String(generated.clone()));
    }
    generated
}

/// Every top-level item that can be cited, each with its `key` and citation key.
pub fn load_citable_items(db: &dyn SqlBackend) -> CoreResult<Vec<Value>> {
    let rows = db.query_rows(
        "SELECT key, data FROM items \
         WHERE deleted = 0 \
           AND (parent_key IS NULL OR parent_key = '') \
           AND item_type NOT IN ('attachment', 'note', 'annotation') \
         ORDER BY date_added, key",
        &[],
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let (Some(key), Some(raw)) = (row.get_str("key"), row.get_str("data")) else {
            continue;
        };
        let Ok(mut map) = serde_json::from_str::<Map<String, Value>>(raw) else {
            continue;
        };
        map.insert("key".to_owned(), Value::String(key.to_owned()));
        out.push(Value::Object(map));
    }
    fill_stored_citation_keys(db, &mut out)?;
    for item in &mut out {
        ensure_item_citekey(item);
    }
    Ok(out)
}

/// The citable item behind item key `key`: the item itself, or the parent of an attachment or
/// note. `None` when it does not exist, is in the trash or is a standalone note.
pub fn citable_item(db: &dyn SqlBackend, key: &str) -> CoreResult<Option<Value>> {
    const MAX_PARENT_HOPS: usize = 2;
    let mut key = key.to_owned();
    for _ in 0..=MAX_PARENT_HOPS {
        let rows = db.query_rows(
            "SELECT key, item_type, parent_key, data, deleted FROM items WHERE key = ?",
            &[SqlValue::Text(key)],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        if row.get_i64("deleted").unwrap_or(0) != 0 {
            return Ok(None);
        }
        if let Some(parent) = row.get_str("parent_key").filter(|p| !p.is_empty()) {
            key = parent.to_owned();
            continue;
        }
        let (Some(row_key), Some(data)) = (row.get_str("key"), row.get_str("data")) else {
            return Ok(None);
        };
        if row.get_str("item_type") == Some("note") {
            return Ok(None);
        }
        let mut data: Map<String, Value> = serde_json::from_str(data)?;
        data.insert("key".to_owned(), Value::String(row_key.to_owned()));
        return Ok(Some(Value::Object(data)));
    }
    Ok(None)
}

fn text<'a>(item: &'a Value, field: &str) -> Option<&'a str> {
    item.get(field).and_then(Value::as_str).map(str::trim)
}

fn normalize_citekey(raw: &str) -> String {
    raw.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The item `query` names: an item key, else a citation key (as written, then ignoring case,
/// then ignoring punctuation). `library` caches [`load_citable_items`] across the queries of one
/// request. A citation key that two items share is an error naming both.
pub fn resolve_cite_item(
    db: &dyn SqlBackend,
    query: &str,
    library: &mut Option<Vec<Value>>,
) -> CoreResult<Option<Value>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(None);
    }
    if let Some(mut item) = citable_item(db, query)? {
        fill_stored_citation_keys(db, std::slice::from_mut(&mut item))?;
        ensure_item_citekey(&mut item);
        return Ok(Some(item));
    }
    if library.is_none() {
        *library = Some(load_citable_items(db)?);
    }
    let items = library.as_deref().unwrap_or_default();
    if let Some(item) = items.iter().find(|item| {
        ["key", "id"]
            .iter()
            .any(|f| text(item, f).is_some_and(|s| s.eq_ignore_ascii_case(query)))
    }) {
        return Ok(Some(item.clone()));
    }
    let normalized = normalize_citekey(query);
    let matches: [&dyn Fn(&str) -> bool; 3] = [
        &|key| key == query,
        &|key| key.eq_ignore_ascii_case(query),
        &|key| !normalized.is_empty() && normalize_citekey(key) == normalized,
    ];
    for matches in matches {
        let found: Vec<&Value> = items
            .iter()
            .filter(|item| {
                ["citationKey", "citation_key"]
                    .iter()
                    .any(|f| text(item, f).is_some_and(matches))
            })
            .collect();
        match found.as_slice() {
            [] => {}
            [item] => return Ok(Some((*item).clone())),
            several => {
                let keys: Vec<&str> = several.iter().filter_map(|i| text(i, "key")).collect();
                return Err(CoreError::http(
                    409,
                    format!(
                        "the citation key \"{query}\" belongs to more than one item ({}); \
                         cite the one you mean by its item key",
                        keys.join(", ")
                    ),
                ));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn a_citation_key_two_items_share_is_reported_instead_of_guessed() {
        let db = RusqliteBackend::open_library(":memory:").expect("library");
        let add = |title: &str, citekey: &str| {
            let input = json!({ "itemType": "book", "title": title, "citationKey": citekey });
            let item = create_item(
                &db,
                input.as_object().expect("object"),
                None,
                CreateItemOptions::default(),
            )
            .expect("create");
            item.data["key"].as_str().expect("key").to_owned()
        };
        let first = add("First", "smith2020");
        let second = add("Second", "smith2020");
        add("Third", "jones2021");

        let mut library = None;
        let err = resolve_cite_item(&db, "smith2020", &mut library).expect_err("ambiguous");
        let message = err.to_string();
        assert!(message.contains(&first) && message.contains(&second), "{message}");

        let by_key = resolve_cite_item(&db, &second, &mut library).expect("by item key");
        assert_eq!(by_key.expect("found")["title"], "Second");
        let unique = resolve_cite_item(&db, "Jones-2021", &mut library).expect("unique");
        assert_eq!(unique.expect("found")["title"], "Third");
    }
}
