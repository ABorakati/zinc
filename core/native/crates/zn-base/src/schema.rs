use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{CoreError, CoreResult};

const RAW_SCHEMA_JSON: &str = include_str!("../schema/schema.json");

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSchema {
    version: u32,
    item_types: Vec<RawItemType>,
    #[serde(default)]
    meta: RawSchemaMeta,
    locales: HashMap<String, RawLocale>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSchemaMeta {
    #[serde(default)]
    fields: HashMap<String, RawFieldMeta>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFieldMeta {
    #[serde(rename = "type", default)]
    field_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawItemType {
    item_type: String,
    fields: Vec<RawField>,
    creator_types: Vec<RawCreatorType>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawField {
    field: String,
    #[serde(default)]
    base_field: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreatorType {
    creator_type: String,
    #[serde(default)]
    primary: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLocale {
    item_types: HashMap<String, String>,
    fields: HashMap<String, String>,
    creator_types: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroSchemaField {
    pub field: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_field: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroSchemaCreatorType {
    pub creator_type: String,
    pub label: String,
    pub primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroSchemaItemType {
    pub item_type: String,
    pub label: String,
    pub fields: Vec<ZoteroSchemaField>,
    pub creator_types: Vec<ZoteroSchemaCreatorType>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoteroSchema {
    pub version: u32,
    pub item_types: Vec<ZoteroSchemaItemType>,
    pub field_labels: HashMap<String, String>,
}

/// Fast per-item-type lookup table used by importers, exporters, and validators.
#[derive(Debug, Clone)]
pub struct ItemTypeSchema {
    pub direct_fields: HashSet<String>,
    pub base_to_field: HashMap<String, String>,
    pub field_to_base: HashMap<String, String>,
    pub creator_types: Vec<(String, bool)>,
}

struct SchemaCache {
    raw_item_types: Vec<RawItemType>,
    api_schema: ZoteroSchema,
    lookup: HashMap<String, ItemTypeSchema>,
    canonical_fields: HashMap<String, String>,
    date_fields: HashSet<String>,
}

static CACHE: OnceLock<SchemaCache> = OnceLock::new();

fn cache() -> &'static SchemaCache {
    CACHE.get_or_init(|| {
        let mut raw: RawSchema =
            serde_json::from_str(RAW_SCHEMA_JSON).expect("embedded schema.json must be valid JSON");
        let loc = raw
            .locales
            .remove("en-US")
            .expect("schema.json must contain en-US locale");

        let mut api_types = Vec::with_capacity(raw.item_types.len());
        let mut lookup = HashMap::with_capacity(raw.item_types.len());
        let mut canonical_fields = HashMap::with_capacity(loc.fields.len() + 8);
        let mut date_fields: HashSet<String> = raw
            .meta
            .fields
            .iter()
            .filter(|(_, m)| m.field_type.as_deref() == Some("date"))
            .map(|(k, _)| k.clone())
            .collect();

        for t in &raw.item_types {
            for f in &t.fields {
                canonical_fields.insert(f.field.to_ascii_lowercase(), f.field.clone());
                if f.base_field.as_deref().is_some_and(|bf| {
                    raw.meta
                        .fields
                        .get(bf)
                        .and_then(|m| m.field_type.as_deref())
                        == Some("date")
                }) {
                    date_fields.insert(f.field.clone());
                }
            }
            if t.item_type == "annotation" {
                continue;
            }
            let mut creator_types: Vec<ZoteroSchemaCreatorType> = t
                .creator_types
                .iter()
                .map(|c| ZoteroSchemaCreatorType {
                    creator_type: c.creator_type.clone(),
                    label: loc
                        .creator_types
                        .get(&c.creator_type)
                        .cloned()
                        .unwrap_or_else(|| c.creator_type.clone()),
                    primary: c.primary,
                })
                .collect();
            creator_types.sort_by_key(|c| !c.primary);

            let mut direct_fields = HashSet::with_capacity(t.fields.len());
            let mut base_to_field = HashMap::new();
            let mut field_to_base = HashMap::new();
            let mut api_fields = Vec::with_capacity(t.fields.len());

            for f in &t.fields {
                if let Some(bf) = &f.base_field {
                    base_to_field
                        .entry(bf.clone())
                        .or_insert_with(|| f.field.clone());
                    field_to_base.insert(f.field.clone(), bf.clone());
                }
                direct_fields.insert(f.field.clone());
                api_fields.push(ZoteroSchemaField {
                    field: f.field.clone(),
                    label: loc
                        .fields
                        .get(&f.field)
                        .cloned()
                        .unwrap_or_else(|| f.field.clone()),
                    base_field: f.base_field.clone(),
                });
            }

            let ct_pairs = creator_types
                .iter()
                .map(|c| (c.creator_type.clone(), c.primary))
                .collect();

            lookup.insert(
                t.item_type.clone(),
                ItemTypeSchema {
                    direct_fields,
                    base_to_field,
                    field_to_base,
                    creator_types: ct_pairs,
                },
            );

            api_types.push(ZoteroSchemaItemType {
                item_type: t.item_type.clone(),
                label: loc
                    .item_types
                    .get(&t.item_type)
                    .cloned()
                    .unwrap_or_else(|| t.item_type.clone()),
                fields: api_fields,
                creator_types,
            });
        }

        for k in loc.fields.keys() {
            canonical_fields.insert(k.to_ascii_lowercase(), k.clone());
        }
        for f in [
            "itemType",
            "dateAdded",
            "dateModified",
            "accessDate",
            "extra",
        ] {
            canonical_fields.insert(f.to_ascii_lowercase(), f.to_owned());
        }

        let api_schema = ZoteroSchema {
            version: raw.version,
            item_types: api_types,
            field_labels: loc.fields,
        };

        SchemaCache {
            raw_item_types: raw.item_types,
            api_schema,
            lookup,
            canonical_fields,
            date_fields,
        }
    })
}

pub fn schema_version() -> u32 {
    cache().api_schema.version
}

/// True for bibliographic date fields stored in Zotero's multipart format
/// (`date`, `filingDate`, `originalDate`, and any type-specific field mapped to them).
/// False for timestamps such as `accessDate`, `dateAdded`, and `dateModified`.
pub fn is_date_field(field: &str) -> bool {
    cache().date_fields.contains(field)
}

pub fn get_schema() -> &'static ZoteroSchema {
    &cache().api_schema
}

/// The schema with labels translated into `locale` (BCP-47, loosely matched).
///
/// `en-US` and unknown locales get a copy of [`get_schema`]; other locales are
/// parsed lazily on first use. See [`crate::schema_l10n`].
pub fn get_schema_for_locale(locale: &str) -> ZoteroSchema {
    crate::schema_l10n::get_schema_for_locale(locale)
}

pub fn item_type_schemas() -> &'static HashMap<String, ItemTypeSchema> {
    &cache().lookup
}

pub fn has_item_type(item_type: &str) -> bool {
    cache().lookup.contains_key(item_type)
}

pub fn canonical_field(name: &str) -> Option<&'static str> {
    cache()
        .canonical_fields
        .get(&name.to_ascii_lowercase())
        .map(|s| s.as_str())
}

pub fn has_field(item_type: &str, field: &str) -> bool {
    cache()
        .lookup
        .get(item_type)
        .map(|t| t.direct_fields.contains(field))
        .unwrap_or(false)
}

pub fn field_for<'a>(item_type: &str, base: &'a str) -> Option<&'a str> {
    let t = cache().lookup.get(item_type)?;
    if t.direct_fields.contains(base) {
        return Some(base);
    }
    t.base_to_field.get(base).map(|s| s.as_str())
}

pub fn creator_type_for<'a>(item_type: &str, wanted: &'a str, fallbacks: &[&'a str]) -> &'a str {
    let Some(t) = cache().lookup.get(item_type) else {
        return wanted;
    };
    let has = |c: &str| t.creator_types.iter().any(|(ct, _)| ct == c);
    if has(wanted) {
        return wanted;
    }
    for &fb in fallbacks {
        if has(fb) {
            return fb;
        }
    }
    if let Some((ct, _)) = t.creator_types.iter().find(|(_, p)| *p) {
        return ct.as_str();
    }
    t.creator_types
        .first()
        .map(|(ct, _)| ct.as_str())
        .unwrap_or(wanted)
}

/// Convert an item's metadata map to another bibliographic `itemType`, remapping shared base fields and unsupported creator types.
pub fn convert_item_type(
    data: &Map<String, Value>,
    item_type: &str,
) -> CoreResult<(Map<String, Value>, Vec<String>)> {
    let raw = &cache().raw_item_types;
    let from_type = data.get("itemType").and_then(Value::as_str).unwrap_or("");
    let is_fixed = |s: &str| matches!(s, "note" | "attachment" | "annotation");
    let from = raw.iter().find(|t| t.item_type == from_type);
    let to = raw.iter().find(|t| t.item_type == item_type);
    let (Some(from), Some(to)) = (from, to) else {
        return Err(CoreError::InvalidInput(format!(
            "cannot change item type from {from_type} to {item_type}"
        )));
    };
    if is_fixed(&from.item_type) || is_fixed(&to.item_type) {
        return Err(CoreError::InvalidInput(format!(
            "cannot change item type from {from_type} to {item_type}"
        )));
    }

    fn base_of(f: &RawField) -> &str {
        f.base_field.as_deref().unwrap_or(&f.field)
    }
    let mut out = data.clone();
    out.insert("itemType".to_owned(), Value::String(item_type.to_owned()));
    let mut dropped = Vec::new();

    for f in &from.fields {
        let value = data.get(&f.field);
        out.remove(&f.field);
        let Some(val) = value else {
            continue;
        };
        if val.is_null() || val.as_str() == Some("") {
            continue;
        }
        let target = to
            .fields
            .iter()
            .find(|t| t.field == f.field)
            .or_else(|| to.fields.iter().find(|t| base_of(t) == base_of(f)));
        if let Some(t) = target {
            out.insert(t.field.clone(), val.clone());
        } else {
            dropped.push(f.field.clone());
        }
    }

    if let Some(Value::Array(creators)) = data.get("creators") {
        let allowed: HashSet<&str> = to
            .creator_types
            .iter()
            .map(|c| c.creator_type.as_str())
            .collect();
        let primary = to
            .creator_types
            .iter()
            .find(|c| c.primary)
            .or_else(|| to.creator_types.first())
            .map(|c| c.creator_type.as_str());
        let mapped: Vec<Value> = creators
            .iter()
            .map(|c| {
                let Some(obj) = c.as_object() else {
                    return c.clone();
                };
                let ct = obj.get("creatorType").and_then(Value::as_str).unwrap_or("");
                if allowed.contains(ct) || primary.is_none() {
                    c.clone()
                } else {
                    let mut m = obj.clone();
                    m.insert(
                        "creatorType".to_owned(),
                        Value::String(primary.unwrap().to_owned()),
                    );
                    Value::Object(m)
                }
            })
            .collect();
        out.insert("creators".to_owned(), Value::Array(mapped));
    }

    Ok((out, dropped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_schema_loads_journal_article() {
        assert!(has_item_type("journalArticle"));
        assert!(!has_item_type("annotation"));
        assert_eq!(
            field_for("bookSection", "publicationTitle"),
            Some("bookTitle")
        );
        assert_eq!(
            canonical_field("publicationtitle"),
            Some("publicationTitle")
        );
    }

    #[test]
    fn date_fields_come_from_schema_meta_and_base_mappings() {
        for field in [
            "date",
            "filingDate",
            "originalDate",
            "dateDecided",
            "dateEnacted",
            "issueDate",
            "priorityDate",
        ] {
            assert!(is_date_field(field), "expected {field} to be a date field");
        }
        for field in [
            "accessDate",
            "dateAdded",
            "dateModified",
            "title",
            "extra",
            "unknownField",
        ] {
            assert!(!is_date_field(field), "expected {field} not to be a date field");
        }
    }

    #[test]
    fn minimal_schema_has_single_locale_and_complete_english_labels() {
        let raw: RawSchema = serde_json::from_str(RAW_SCHEMA_JSON).expect("valid minimal schema");
        assert_eq!(raw.locales.len(), 1);
        let en = raw.locales.get("en-US").expect("en-US locale");
        for t in &raw.item_types {
            assert!(
                en.item_types.get(&t.item_type).is_some_and(|s| !s.is_empty()),
                "missing label for itemType {}",
                t.item_type
            );
            for f in &t.fields {
                assert!(
                    en.fields.get(&f.field).is_some_and(|s| !s.is_empty()),
                    "missing label for field {}",
                    f.field
                );
            }
            for c in &t.creator_types {
                assert!(
                    en.creator_types
                        .get(&c.creator_type)
                        .is_some_and(|s| !s.is_empty()),
                    "missing label for creatorType {}",
                    c.creator_type
                );
            }
        }
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    include!("schema_parity_tests.rs");
}
