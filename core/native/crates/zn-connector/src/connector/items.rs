//! Translator output -> zotero-next items, creators, tags, child notes, and linked-URL attachments (`core/src/connector/items.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::connector::proxy::{to_proper, ProxyInfo};
use zn_db::db::items::{create_item, CreateItemOptions};
use zn_base::error::CoreResult;
use zn_db::files::storage::now_iso_utc;
use zn_base::schema::{field_for, get_schema, has_item_type, item_type_schemas};
use zn_search::search::fts::index_item;
use zn_base::traits::{Clock, SqlBackend};
use zn_base::types::{Creator, Tag};

const NOT_FIELDS: &[&str] = &[
    "id",
    "sessionID",
    "attachments",
    "notes",
    "seeAlso",
    "tags",
    "creators",
    "key",
    "version",
    "dateAdded",
    "dateModified",
    "complete",
    "itemID",
    "libraryID",
    "collections",
    "relations",
    "mimeType",
    "proxy",
    "hasAttachmentResolvers",
    "hasPrimaryAttachment",
    "deleted",
    "parentItem",
    "itemType",
    "uri",
    "isOpenAccess",
    "referrer",
    "snapshot",
    "linkMode",
];

fn not_fields_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| NOT_FIELDS.iter().copied().collect())
}

fn base_of_map() -> &'static HashMap<String, String> {
    static MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for t in &get_schema().item_types {
            for f in &t.fields {
                if let Some(bf) = &f.base_field {
                    m.insert(f.field.clone(), bf.clone());
                }
            }
        }
        m
    })
}

pub(crate) fn val_to_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => {
            if *b {
                "true".to_owned()
            } else {
                "false".to_owned()
            }
        }
        _ => String::new(),
    }
}

pub(crate) fn resolve_iso_now(db: &dyn SqlBackend, clock: Option<&dyn Clock>) -> String {
    if let Some(c) = clock {
        return c.now_iso();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = db;
        now_iso_utc()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = now_iso_utc;
        db.query_rows("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now') AS ts", &[])
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_str("ts")).map(str::to_owned))
            .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
    }
}

pub fn normalize_access_date_at(v: Option<&Value>, now_iso: &str) -> String {
    let s = v.map(val_to_str).unwrap_or_default();
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "CURRENT_TIMESTAMP" {
        now_iso.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn normalize_access_date(v: Option<&Value>) -> String {
    normalize_access_date_at(v, &now_iso_utc())
}

/// Creator objects of a translator: `{firstName,lastName,creatorType,fieldMode?} / {name,creatorType}`.
pub fn convert_creators(raw: Option<&Value>, item_type: &str) -> Vec<Creator> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let schema = item_type_schemas().get(item_type);
    let valid: HashSet<&str> = schema
        .map(|s| s.creator_types.iter().map(|(ct, _)| ct.as_str()).collect())
        .unwrap_or_default();
    let primary = schema
        .and_then(|s| {
            s.creator_types
                .iter()
                .find(|(_, p)| *p)
                .or_else(|| s.creator_types.first())
                .map(|(ct, _)| ct.as_str())
        })
        .unwrap_or("author");

    let mut out = Vec::new();
    for c in arr {
        let Some(o) = c.as_object() else {
            continue;
        };
        let requested = o.get("creatorType").map(val_to_str).unwrap_or_default();
        let creator_type = if !requested.is_empty() && valid.contains(requested.as_str()) {
            requested
        } else {
            primary.to_owned()
        };
        let first = o
            .get("firstName")
            .map(val_to_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let last = o
            .get("lastName")
            .map(val_to_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let name_prop = o
            .get("name")
            .map(val_to_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let field_mode_1 = match o.get("fieldMode") {
            Some(Value::Number(n)) => n.as_i64() == Some(1) || n.as_f64() == Some(1.0),
            Some(Value::String(s)) => s == "1",
            _ => false,
        };
        let single = if !name_prop.is_empty() {
            name_prop
        } else if field_mode_1 {
            last.clone()
        } else {
            String::new()
        };
        if !single.is_empty() && first.is_empty() {
            out.push(Creator {
                creator_type,
                first_name: None,
                last_name: None,
                name: Some(single),
            });
        } else if !first.is_empty() || !last.is_empty() {
            out.push(Creator {
                creator_type,
                first_name: Some(first),
                last_name: Some(last),
                name: None,
            });
        }
    }
    out
}

/// Tags of a translator: strings or `{tag, type}`. The Connector saves them all as automatic (type 1) tags.
pub fn convert_tags(raw: Option<&Value>, tag_type: u32) -> Vec<Tag> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for t in arr {
        let raw_tag = if let Some(o) = t.as_object() {
            o.get("tag").map(val_to_str).unwrap_or_default()
        } else {
            val_to_str(t)
        };
        let tag = raw_tag.trim().to_owned();
        if tag.is_empty() || !seen.insert(tag.clone()) {
            continue;
        }
        out.push(Tag {
            tag,
            tag_type: Some(tag_type),
        });
    }
    out
}

/// Item fields only: maps base/type-specific field names, parks unknown-for-type fields in Extra.
pub fn convert_fields_at(
    raw: &Map<String, Value>,
    item_type: &str,
    now_iso: &str,
) -> Map<String, Value> {
    let schema = item_type_schemas().get(item_type);
    let labels = &get_schema().field_labels;
    let valid: HashSet<&str> = schema
        .map(|s| s.direct_fields.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let not_fields = not_fields_set();
    let base_map = base_of_map();

    let mut out = Map::new();
    let mut extra: Vec<String> = Vec::new();
    for (k, v) in raw {
        if not_fields.contains(k.as_str()) {
            continue;
        }
        let value = val_to_str(v);
        if value.trim().is_empty() {
            continue;
        }
        let mut field: Option<&str> = None;
        if k == "extra" || k == "accessDate" || valid.contains(k.as_str()) {
            field = Some(k.as_str());
        } else if k == "note" && item_type == "note" {
            field = Some("note");
        } else {
            let base = base_map.get(k).map(String::as_str).unwrap_or(k.as_str());
            if let Some(mapped) = field_for(item_type, base) {
                if valid.contains(mapped) {
                    field = Some(mapped);
                }
            }
        }
        if let Some(f) = field {
            if f == "accessDate" {
                out.insert(
                    "accessDate".to_owned(),
                    Value::String(normalize_access_date_at(Some(v), now_iso)),
                );
            } else if f == "extra" {
                extra.insert(0, value);
            } else if !out.contains_key(f) {
                out.insert(f.to_owned(), Value::String(value));
            }
        } else if let Some(label) = labels.get(k) {
            extra.push(format!("{label}: {value}"));
        }
    }
    if !extra.is_empty() {
        out.insert("extra".to_owned(), Value::String(extra.join("\n")));
    }
    out
}

pub fn convert_fields(raw: &Map<String, Value>, item_type: &str) -> Map<String, Value> {
    convert_fields_at(raw, item_type, &now_iso_utc())
}

pub fn note_html(raw: Option<&Value>) -> String {
    let Some(v) = raw else {
        return String::new();
    };
    let s = if let Some(o) = v.as_object() {
        o.get("note").map(val_to_str).unwrap_or_default()
    } else {
        val_to_str(v)
    };
    s.trim().to_owned()
}

/// Plain text typed in the extension's note box -> HTML (text starting with `"<"` is taken as HTML already).
pub fn user_note_to_html(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.starts_with('<') {
        return t.to_owned();
    }
    let mut out = String::with_capacity(t.len() + 16);
    for line in t.split('\n') {
        let l = line.strip_suffix('\r').unwrap_or(line);
        out.push_str("<p>");
        for ch in l.chars() {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                _ => out.push(ch),
            }
        }
        out.push_str("</p>");
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedItem {
    /// the extension's id for the item (`item.id`)
    pub connector_id: String,
    pub key: String,
    /// extension attachment id -> key, for attachments created here (linked URLs)
    pub attachments: BTreeMap<String, String>,
}

/// Create one translated item (with its notes and link attachments) in a library, or in a collection of it.
pub fn save_translated_item_at(
    db: &dyn SqlBackend,
    raw: &Map<String, Value>,
    library_id: Option<i64>,
    collection_key: Option<&str>,
    tags: &[Tag],
    proxy: Option<&ProxyInfo>,
    now_iso: &str,
) -> CoreResult<SavedItem> {
    let requested = raw.get("itemType").map(val_to_str).unwrap_or_default();
    let item_type = if has_item_type(&requested) && requested != "attachment" {
        requested
    } else {
        "document".to_owned()
    };
    let mut fields = convert_fields_at(raw, &item_type, now_iso);
    if let Some(Value::String(u)) = fields.get("url").cloned() {
        fields.insert("url".to_owned(), Value::String(to_proper(proxy, &u)));
    }
    let creators = convert_creators(raw.get("creators"), &item_type);
    let mut merged_tags = convert_tags(raw.get("tags"), 1);
    merged_tags.extend_from_slice(tags);

    let mut data = fields;
    data.insert("itemType".to_owned(), Value::String(item_type.clone()));
    data.insert("tags".to_owned(), serde_json::to_value(&merged_tags)?);
    data.insert(
        "collections".to_owned(),
        Value::Array(
            collection_key
                .filter(|s| !s.is_empty())
                .map(|c| vec![Value::String(c.to_owned())])
                .unwrap_or_default(),
        ),
    );
    data.insert("relations".to_owned(), Value::Object(Map::new()));
    if !creators.is_empty() && item_type != "note" {
        data.insert("creators".to_owned(), serde_json::to_value(&creators)?);
    }
    if item_type == "note" {
        data.insert("note".to_owned(), Value::String(note_html(raw.get("note"))));
    }

    let connector_id = raw.get("id").map(val_to_str).unwrap_or_default();
    let mut saved = SavedItem {
        connector_id,
        key: String::new(),
        attachments: BTreeMap::new(),
    };

    let detail = create_item(
        db,
        &data,
        library_id,
        CreateItemOptions {
            key: None,
            now_iso: Some(now_iso.to_owned()),
        },
    )?;
    saved.key = detail
        .data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    if item_type != "note" {
        if let Some(notes) = raw.get("notes").and_then(Value::as_array) {
            for n in notes {
                let html = note_html(Some(n));
                if !html.is_empty() {
                    let mut note_data = Map::new();
                    note_data.insert("itemType".to_owned(), Value::String("note".to_owned()));
                    note_data.insert("note".to_owned(), Value::String(html));
                    note_data.insert("parentItem".to_owned(), Value::String(saved.key.clone()));
                    let note_tags = convert_tags(n.as_object().and_then(|o| o.get("tags")), 1);
                    note_data.insert("tags".to_owned(), serde_json::to_value(&note_tags)?);
                    create_item(
                        db,
                        &note_data,
                        None,
                        CreateItemOptions {
                            key: None,
                            now_iso: Some(now_iso.to_owned()),
                        },
                    )?;
                }
            }
        }
        if let Some(attachments) = raw.get("attachments").and_then(Value::as_array) {
            for a in attachments {
                let Some(ao) = a.as_object() else {
                    continue;
                };
                if ao.get("snapshot") != Some(&Value::Bool(false)) {
                    continue;
                }
                let raw_url = ao.get("url").map(val_to_str).unwrap_or_default();
                let url = to_proper(proxy, raw_url.trim());
                if url.is_empty() || !is_http_url(&url) {
                    continue;
                }
                let mime = ao.get("mimeType").map(val_to_str).unwrap_or_default();
                let title_raw = ao.get("title").map(val_to_str).unwrap_or_default();
                let title = title_raw.trim();
                let att_tags = convert_tags(ao.get("tags"), 1);

                let mut att_data = Map::new();
                att_data.insert("itemType".to_owned(), Value::String("attachment".to_owned()));
                att_data.insert("linkMode".to_owned(), Value::String("linked_url".to_owned()));
                att_data.insert("parentItem".to_owned(), Value::String(saved.key.clone()));
                att_data.insert(
                    "title".to_owned(),
                    Value::String(if title.is_empty() {
                        url.clone()
                    } else {
                        title.to_owned()
                    }),
                );
                att_data.insert("url".to_owned(), Value::String(url));
                att_data.insert(
                    "accessDate".to_owned(),
                    Value::String(now_iso.to_owned()),
                );
                att_data.insert("contentType".to_owned(), Value::String(mime));
                att_data.insert("tags".to_owned(), serde_json::to_value(&att_tags)?);

                let att = create_item(
                    db,
                    &att_data,
                    None,
                    CreateItemOptions {
                        key: None,
                        now_iso: Some(now_iso.to_owned()),
                    },
                )?;
                let aid = ao.get("id").map(val_to_str).unwrap_or_default();
                if !aid.is_empty() {
                    if let Some(att_key) = att.data.get("key").and_then(Value::as_str) {
                        saved.attachments.insert(aid, att_key.to_owned());
                    }
                }
            }
        }
    }

    index_item(db, &saved.key)?;
    Ok(saved)
}

fn is_http_url(url: &str) -> bool {
    let lower = url.get(..8).map(|s| s.to_ascii_lowercase());
    lower.as_deref().is_some_and(|s| s.starts_with("http://") || s.starts_with("https://"))
}

pub fn save_translated_item(
    db: &dyn SqlBackend,
    raw: &Map<String, Value>,
    collection_key: Option<&str>,
    tags: &[Tag],
    proxy: Option<&ProxyInfo>,
) -> CoreResult<SavedItem> {
    let now = resolve_iso_now(db, None);
    save_translated_item_at(db, raw, None, collection_key, tags, proxy, &now)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::collections::{create_collection, CreateCollectionOptions};
    use zn_db::db::items::get_item_detail;
    use zn_db::db::rusqlite_backend::RusqliteBackend;
    use serde_json::json;

    #[test]
    fn converts_base_fields_extra_and_creators() {
        let raw: Map<String, Value> = serde_json::from_value(json!({
            "id": "c1",
            "itemType": "conferencePaper",
            "title": "A paper at a conference",
            "publicationTitle": "Proc. of Things",
            "creators": [
                { "lastName": "ACME Consortium", "fieldMode": 1, "creatorType": "author" },
                { "firstName": "A", "lastName": "B", "creatorType": "bogus" }
            ],
            "numPages": "12",
            "extra": "PMID: 1",
            "libraryCatalog": "Crossref",
            "complete": true,
            "mimeType": "x",
            "attachments": []
        }))
        .unwrap();

        let fields = convert_fields_at(&raw, "conferencePaper", "2026-01-01T00:00:00Z");
        assert_eq!(
            fields.get("proceedingsTitle").and_then(Value::as_str),
            Some("Proc. of Things")
        );
        assert!(fields.get("publicationTitle").is_none());
        assert_eq!(
            fields.get("libraryCatalog").and_then(Value::as_str),
            Some("Crossref")
        );
        assert_eq!(
            fields.get("extra").and_then(Value::as_str),
            Some("PMID: 1\n# of Pages: 12")
        );
        assert!(fields.get("complete").is_none());

        let creators = convert_creators(raw.get("creators"), "conferencePaper");
        assert_eq!(
            creators,
            vec![
                Creator {
                    creator_type: "author".into(),
                    first_name: None,
                    last_name: None,
                    name: Some("ACME Consortium".into()),
                },
                Creator {
                    creator_type: "author".into(),
                    first_name: Some("A".into()),
                    last_name: Some("B".into()),
                    name: None,
                },
            ]
        );
    }

    #[test]
    fn saves_translated_item_with_notes_and_linked_url_only() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_collection(
            &db,
            "TestColl",
            None,
            None,
            CreateCollectionOptions {
                key: Some("COLLAAA1".into()),
            },
        )
        .unwrap();
        let raw: Map<String, Value> = serde_json::from_value(json!({
            "id": "item1",
            "itemType": "journalArticle",
            "title": "Outcomes after liver transplantation",
            "creators": [
                { "firstName": "Jane", "lastName": "Smith", "creatorType": "author" }
            ],
            "publicationTitle": "BMJ",
            "DOI": "10.1136/bmj-2023-078378",
            "url": "https://www-bmj-com.ezproxy.example/content/383/1",
            "accessDate": "CURRENT_TIMESTAMP",
            "tags": ["liver", { "tag": "transplant", "type": 0 }],
            "notes": [{ "note": "<p>Translator note</p>" }],
            "attachments": [
                { "id": "att1", "title": "Full Text PDF", "url": "https://www.bmj.com/x.pdf", "mimeType": "application/pdf" },
                { "id": "att2", "title": "Publisher link", "url": "https://www.bmj.com/content/383/1", "mimeType": "text/html", "snapshot": false }
            ]
        }))
        .unwrap();
        let proxy = ProxyInfo {
            scheme: "%h.ezproxy.example/%p".into(),
            hosts: vec![],
        };

        let saved = save_translated_item_at(
            &db,
            &raw,
            None,
            Some("COLLAAA1"),
            &[],
            Some(&proxy),
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        assert_eq!(saved.connector_id, "item1");
        assert_eq!(saved.attachments.len(), 1);
        assert!(saved.attachments.contains_key("att2"));

        let detail = get_item_detail(&db, &saved.key).unwrap().unwrap();
        assert_eq!(
            detail.data.get("url").and_then(Value::as_str),
            Some("https://www.bmj.com/content/383/1")
        );
        assert_eq!(detail.collections, vec!["COLLAAA1".to_owned()]);
        assert_eq!(detail.children.len(), 2);
    }

    #[test]
    fn user_note_to_html_escapes_and_preserves_html() {
        assert_eq!(user_note_to_html("   "), "");
        assert_eq!(user_note_to_html("<b>hi</b>"), "<b>hi</b>");
        assert_eq!(
            user_note_to_html("a & b\r\nc < d > e"),
            "<p>a &amp; b</p><p>c &lt; d &gt; e</p>"
        );
    }
}
