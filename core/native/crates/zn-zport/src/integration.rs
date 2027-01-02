//! Word processor integration protocol (`/connector/document/*` and `/zotero-next/integration/*`)
//! plus pure Zotero field-code, document-preferences XML/JSON, and rich-text Run helpers.
//!
//! Mirrors `core/src/zport/integration.ts` and `core/src/cite/docfields.ts` as a portable,
//! synchronous, `wasm32`-clean state machine over `SqlBackend`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use zn_bbt::export_bibtex::item_to_csl;
use zn_base::error::CoreResult;
use zn_base::http::{header, json_response, text_response};
use zn_base::traits::SqlBackend;
use zn_base::types::{ApiRequest, ApiResponse};

pub const CITATION_SCHEMA: &str =
    "https://github.com/citation-style-language/schema/raw/master/csl-citation.json";
pub const ZOTERO_STYLE_PREFIX: &str = "http://www.zotero.org/styles/";
pub const FIELD_PREFIX: &str = "ADDIN ZOTERO_";

pub const ICON_STOP: i64 = 0;
pub const ICON_WARNING: i64 = 1;
pub const ICON_CAUTION: i64 = 2;
pub const BTN_OK: i64 = 0;
pub const BTN_OK_CANCEL: i64 = 1;
pub const BTN_YES_NO: i64 = 2;

// -----------------------------------------------------------------------------
// Portable random IDs & field code helpers (docfields.ts)
// -----------------------------------------------------------------------------

const ID_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
static RNG_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn random_id(len: usize) -> String {
    let mut state = RNG_COUNTER
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(0x9E37_79B9_7F4A_7C15);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        state ^= nanos;
    }
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let idx = (state as usize) % ID_CHARS.len();
        out.push(ID_CHARS[idx] as char);
    }
    out
}

pub fn new_citation_id() -> String {
    random_id(8)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationItem {
    pub id: Value,
    #[serde(default)]
    pub uris: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_data: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(rename = "suppress-author", default, skip_serializing_if = "Option::is_none")]
    pub suppress_author: Option<bool>,
    #[serde(rename = "author-only", default, skip_serializing_if = "Option::is_none")]
    pub author_only: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationProperties {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formatted_citation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_citation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dont_update: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsorted: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationData {
    #[serde(rename = "citationID")]
    pub citation_id: String,
    #[serde(default)]
    pub properties: CitationProperties,
    pub citation_items: Vec<CitationItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BibliographyData {
    #[serde(default)]
    pub uncited: Vec<Value>,
    #[serde(default)]
    pub omitted: Vec<Value>,
    #[serde(default)]
    pub custom: Vec<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedFieldCode {
    Item(CitationData),
    Bibl(BibliographyData),
}

/// Drop the switches Word appends after a field's data when the field is edited or copied in Word
/// (`\* MERGEFORMAT`, `\* CHARFORMAT`); Zotero ignores them.
fn strip_word_switches(code: &str) -> &str {
    let mut c = code.trim_end();
    while let Some(pos) = c.rfind('\\') {
        let tail = c[pos + 1..].trim();
        let mut chars = tail.chars();
        let is_switch = matches!(chars.next(), Some('*' | '#' | '@' | '!'))
            && {
                let word = chars.as_str().trim_start();
                !word.is_empty() && word.chars().all(|ch| ch.is_ascii_alphabetic())
            };
        if !is_switch {
            break;
        }
        c = c[..pos].trim_end();
    }
    c
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawFieldKind {
    Item,
    Bibl,
}

const LOCATOR_TYPE_TERMS: &[&str] = &[
    "page",
    "book",
    "chapter",
    "column",
    "figure",
    "folio",
    "issue",
    "line",
    "note",
    "opus",
    "paragraph",
    "part",
    "section",
    "sub verbo",
    "volume",
    "verse",
];

fn strip_ascii_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn strip_ascii_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() >= suffix.len() {
        let split = s.len() - suffix.len();
        if s.is_char_boundary(split) && s[split..].eq_ignore_ascii_case(suffix) {
            return Some(&s[..split]);
        }
    }
    None
}

fn token_boundary_ok(rest: &str) -> bool {
    rest.chars()
        .next()
        .is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
}

/// Strip leading `"ADDIN ZOTERO_"` or `"ZOTERO_"` prefix (ASCII case-insensitive), returning the
/// inner wire code (`"ITEM ..."`, `"CITATION ..."`, `"BIBL ..."`, `"TEMP"`, etc.).
fn strip_addin_zotero_prefix(code: &str) -> &str {
    let trimmed = code.trim();
    if let Some(after_addin) = strip_ascii_prefix_ci(trimmed, "ADDIN") {
        let after_ws = after_addin.trim_start();
        if !after_ws.is_empty()
            && after_ws.len() < after_addin.len()
            && let Some(after_zotero) = strip_ascii_prefix_ci(after_ws, "ZOTERO_")
        {
            return after_zotero.trim_start();
        }
    }
    if let Some(after_zotero) = strip_ascii_prefix_ci(trimmed, "ZOTERO_") {
        return after_zotero.trim_start();
    }
    trimmed
}

/// Classify a full stored field code (`ADDIN ZOTERO_ITEM ...`, `ADDIN ZOTERO_CITATION ...`,
/// `ADDIN ZOTERO_BIBL ...`) following upstream Zotero's `Field.loadExisting` (`ITEM`, `CITATION`,
/// `BIBL`). Non-Zotero `ADDIN` fields (e.g. `ADDIN EN.CITE`) return `None`.
fn classify_full_field_code(code: &str) -> Option<(RawFieldKind, &str)> {
    let c = strip_word_switches(code.trim());
    let after_addin = strip_ascii_prefix_ci(c, "ADDIN")?;
    let after_ws = after_addin.trim_start();
    if after_ws.is_empty() || after_ws.len() == after_addin.len() {
        return None;
    }
    let after_zotero = strip_ascii_prefix_ci(after_ws, "ZOTERO_")?;
    classify_inner_field_code(after_zotero)
}

/// Classify a wire field code (with or without `ADDIN ZOTERO_` / `ZOTERO_` prefix).
fn classify_wire_field_kind(wire_code: &str) -> Option<RawFieldKind> {
    let c = strip_word_switches(wire_code.trim());
    let inner = strip_addin_zotero_prefix(c);
    classify_inner_field_code(inner).map(|(kind, _)| kind)
}

fn classify_inner_field_code(inner: &str) -> Option<(RawFieldKind, &str)> {
    let inner = inner.trim_start();
    for kw in ["ITEM", "CITATION"] {
        if let Some(rest) = strip_ascii_prefix_ci(inner, kw)
            && token_boundary_ok(rest)
        {
            return Some((RawFieldKind::Item, rest.trim_start()));
        }
    }
    if let Some(rest) = strip_ascii_prefix_ci(inner, "BIBL")
        && token_boundary_ok(rest)
    {
        return Some((RawFieldKind::Bibl, rest.trim_start()));
    }
    None
}

/// Extract the outer `{ ... }` JSON slice from a field body, mirroring upstream Zotero's
/// `Field.prototype.getCode()` (`code.substring(code.indexOf('{'), code.lastIndexOf('}') + 1)`).
/// This automatically tolerates `CSL_CITATION`, `CSL_ITEM`, LibreOffice `RND...` suffixes, and
/// Word field switches.
fn extract_json_object_slice(rest: &str) -> Option<&str> {
    let start = rest.find('{')?;
    let end = rest.rfind('}')?;
    if end > start {
        Some(&rest[start..=end])
    } else {
        None
    }
}

/// Parse JSON from a citation field, applying upstream Zotero's 2.1b1 double-brace repair if a
/// direct parse fails (`{{...}}` -> `{...}`).
fn parse_json_lenient(json_slice: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(json_slice) {
        return Some(v);
    }
    if json_slice.starts_with("{{") && json_slice.ends_with("}}") {
        let repaired = &json_slice[1..json_slice.len() - 1];
        if let Ok(v) = serde_json::from_str::<Value>(repaired) {
            return Some(v);
        }
    }
    if json_slice.contains("{{") && json_slice.contains("}}") {
        let repaired = json_slice.replace("{{", "{").replace("}}", "}");
        if let Ok(v) = serde_json::from_str::<Value>(&repaired) {
            return Some(v);
        }
    }
    None
}

fn value_as_flexible_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn value_as_flexible_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn value_as_flexible_usize(v: &Value) -> Option<usize> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .and_then(|u| usize::try_from(u).ok())
            .or_else(|| n.as_i64().map(|i| usize::try_from(i.max(0)).unwrap_or(0)))
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.max(0.0) as usize)),
        Value::String(s) => s.trim().parse::<i64>().ok().map(|i| usize::try_from(i.max(0)).unwrap_or(0)),
        _ => None,
    }
}

fn parse_locator_label(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .and_then(|idx| LOCATOR_TYPE_TERMS.get(idx as usize))
            .map(|s| (*s).to_owned()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn collect_legacy_uri_value(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Array(arr) => {
            for entry in arr {
                if let Some(s) = entry.as_str()
                    && !s.is_empty()
                    && !out.iter().any(|u| u == s)
                {
                    out.push(s.to_owned());
                }
            }
        }
        Value::String(s) if !s.is_empty() => {
            if !out.iter().any(|u| u == s) {
                out.push(s.clone());
            }
        }
        _ => {}
    }
}

/// Convert a parsed JSON `Value` into `CitationData`, mirroring upstream Zotero's
/// `CitationField.prototype.unserialize()` + `upgradeCruft()` so real-world citations from any
/// Zotero/Word/LibreOffice version parse without silently dropping items.
fn parse_citation_data_value(val: Value) -> Option<CitationData> {
    let Value::Object(mut obj) = val else {
        return None;
    };

    // Upstream upgradeCruft(): recover uppercase Zotero 2.x `CITATIONITEMS` and Mac Word
    // "All Caps" formatting (`CITATIONID` / `PROPERTIES` / `SCHEMA`).
    if !obj.contains_key("citationItems")
        && let Some(Value::Array(upper_items)) = obj.remove("CITATIONITEMS")
    {
        let mut normalized = Vec::with_capacity(upper_items.len());
        for entry in upper_items {
            if let Value::Object(map) = entry {
                let mut m = Map::new();
                for (k, v) in map {
                    let nk = if k == "ITEMID" {
                        "itemID".to_owned()
                    } else {
                        k.to_ascii_lowercase()
                    };
                    m.insert(nk, v);
                }
                normalized.push(Value::Object(m));
            }
        }
        obj.insert("citationItems".to_owned(), Value::Array(normalized));
    }

    let mut all_caps_corrupted = false;
    if !obj.contains_key("citationID")
        && let Some(cid) = obj.remove("CITATIONID")
    {
        all_caps_corrupted = true;
        obj.insert("citationID".to_owned(), cid);
        if let Some(Value::Object(upper_props)) = obj.remove("PROPERTIES") {
            let props_entry = obj
                .entry("properties".to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(pm) = props_entry {
                if let Some(ni) = upper_props.get("NOTEINDEX") {
                    pm.insert("noteIndex".to_owned(), ni.clone());
                }
                if let Some(un) = upper_props.get("UNSORTED") {
                    pm.insert("unsorted".to_owned(), un.clone());
                }
            }
        }
        obj.remove("SCHEMA");
    }

    let raw_items = match obj.remove("citationItems") {
        Some(Value::Array(arr)) => arr,
        _ => return None,
    };

    let citation_id = obj
        .remove("citationID")
        .and_then(|v| value_as_flexible_string(&v))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(new_citation_id);

    let schema = obj
        .remove("schema")
        .and_then(|v| match v {
            Value::String(s) => Some(s),
            _ => None,
        });

    let top_sort = obj.remove("sort");
    let top_custom = obj.remove("custom");

    let mut properties = CitationProperties::default();
    match obj.remove("properties") {
        None | Some(Value::Null) => {}
        Some(Value::Object(mut pm)) => {
            if let Some(v) = pm.remove("formattedCitation") {
                properties.formatted_citation = value_as_flexible_string(&v);
            }
            if let Some(v) = pm.remove("plainCitation") {
                properties.plain_citation = value_as_flexible_string(&v);
            }
            if let Some(v) = pm.remove("noteIndex") {
                properties.note_index = value_as_flexible_usize(&v);
            }
            if let Some(v) = pm.remove("dontUpdate") {
                properties.dont_update = value_as_flexible_bool(&v);
            }
            if let Some(v) = pm.remove("custom") {
                properties.custom = value_as_flexible_string(&v);
            }
            if let Some(v) = pm.remove("unsorted") {
                properties.unsorted = value_as_flexible_bool(&v);
            }
            properties.extra = pm;
        }
        Some(_) => return None,
    }
    if properties.unsorted.is_none()
        && let Some(ref s) = top_sort
        && let Some(sort_bool) = value_as_flexible_bool(s)
    {
        properties.unsorted = Some(!sort_bool);
    }
    if properties.custom.is_none()
        && let Some(ref c) = top_custom
        && let Some(cust_str) = value_as_flexible_string(c)
    {
        properties.custom = Some(cust_str);
    }

    let mut citation_items = Vec::with_capacity(raw_items.len());
    for entry in raw_items {
        let Value::Object(mut im) = entry else {
            return None;
        };
        if all_caps_corrupted {
            im.remove("uris");
            im.remove("uri");
            im.remove("itemdata");
            im.remove("itemData");
        }
        let id = im
            .remove("id")
            .or_else(|| im.get("itemID").cloned())
            .or_else(|| im.get("key").cloned())
            .unwrap_or_else(|| Value::from(0));

        let mut uris = match im.remove("uris") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(arr)) => {
                let mut v = Vec::with_capacity(arr.len());
                for u in arr {
                    let Value::String(s) = u else {
                        return None;
                    };
                    v.push(s);
                }
                v
            }
            Some(_) => return None,
        };
        if let Some(v) = im.remove("uri") {
            collect_legacy_uri_value(&v, &mut uris);
        }

        let item_data = im
            .remove("itemData")
            .or_else(|| im.remove("itemdata"))
            .and_then(|v| match v {
                Value::Object(mut m) => {
                    if !m.contains_key("title-short")
                        && let Some(st) = m.remove("shortTitle")
                    {
                        m.insert("title-short".to_owned(), st);
                    }
                    Some(m)
                }
                _ => None,
            });

        let locator = im
            .remove("locator")
            .and_then(|v| value_as_flexible_string(&v));

        let label = im
            .remove("label")
            .or_else(|| im.remove("locatorType"))
            .and_then(|v| parse_locator_label(&v));

        let prefix = im
            .remove("prefix")
            .and_then(|v| value_as_flexible_string(&v));

        let suffix = im
            .remove("suffix")
            .and_then(|v| value_as_flexible_string(&v));

        let suppress_author = im
            .remove("suppress-author")
            .or_else(|| im.remove("suppressAuthor"))
            .and_then(|v| value_as_flexible_bool(&v));

        let author_only = im
            .remove("author-only")
            .or_else(|| im.remove("authorOnly"))
            .and_then(|v| value_as_flexible_bool(&v));

        citation_items.push(CitationItem {
            id,
            uris,
            item_data,
            locator,
            label,
            prefix,
            suffix,
            suppress_author,
            author_only,
            extra: im,
        });
    }

    Some(CitationData {
        citation_id,
        properties,
        citation_items,
        schema,
        extra: obj,
    })
}

/// Parse legacy pre-Zotero-1.0 citation field codes (`id1|id2_p12|g3_`), matching upstream
/// `CitationField.unserializePreZotero1_0`.
fn parse_pre_zotero_1_0_citation(rest: &str) -> Option<CitationData> {
    let trimmed = rest.trim();
    if !trimmed.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let underscore_idx = trimmed.find('_')?;
    let last_idx = trimmed.rfind('_')?;
    let item_ids: Vec<&str> = trimmed[..underscore_idx]
        .split('|')
        .filter(|s| !s.is_empty())
        .collect();
    if item_ids.is_empty() {
        return None;
    }
    let locators: Option<Vec<&str>> = if last_idx > underscore_idx + 1 {
        Some(trimmed[underscore_idx + 1..last_idx].split('|').collect())
    } else {
        None
    };
    let mut items = Vec::with_capacity(item_ids.len());
    for (i, raw_id) in item_ids.iter().enumerate() {
        let mut locator = None;
        let mut label = None;
        if let Some(ref locs) = locators
            && let Some(raw_loc) = locs.get(i)
            && !raw_loc.is_empty()
        {
            let mut chars = raw_loc.chars();
            let prefix_ch = chars.next();
            let loc_val = chars.as_str();
            if !loc_val.is_empty() {
                locator = Some(loc_val.to_owned());
            }
            label = match prefix_ch {
                Some('p') => Some("page".to_owned()),
                Some('g') => Some("paragraph".to_owned()),
                Some('l') => Some("line".to_owned()),
                _ => None,
            };
        }
        items.push(CitationItem {
            id: Value::String((*raw_id).to_owned()),
            uris: Vec::new(),
            item_data: None,
            locator,
            label,
            prefix: None,
            suffix: None,
            suppress_author: None,
            author_only: None,
            extra: Map::new(),
        });
    }
    Some(CitationData {
        citation_id: new_citation_id(),
        properties: CitationProperties::default(),
        citation_items: items,
        schema: None,
        extra: Map::new(),
    })
}

fn parse_bibliography_data_value(val: Value) -> Option<BibliographyData> {
    let Value::Object(mut obj) = val else {
        return None;
    };
    let uncited = match obj.remove("uncited") {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    let omitted = match obj.remove("omitted") {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    let custom = match obj.remove("custom") {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    Some(BibliographyData {
        uncited,
        omitted,
        custom,
        extra: obj,
    })
}

fn parse_classified_field(kind: RawFieldKind, rest: &str) -> Option<ParsedFieldCode> {
    match kind {
        RawFieldKind::Item => {
            if let Some(json_slice) = extract_json_object_slice(rest) {
                let val = parse_json_lenient(json_slice)?;
                let data = parse_citation_data_value(val)?;
                return Some(ParsedFieldCode::Item(data));
            }
            if !rest.contains('{')
                && let Some(data) = parse_pre_zotero_1_0_citation(rest)
            {
                return Some(ParsedFieldCode::Item(data));
            }
            None
        }
        RawFieldKind::Bibl => {
            if let Some(json_slice) = extract_json_object_slice(rest) {
                let val: Value = serde_json::from_str(json_slice).ok()?;
                let data = parse_bibliography_data_value(val)?;
                return Some(ParsedFieldCode::Bibl(data));
            }
            // Bare bibliography field with no JSON object (`ADDIN ZOTERO_BIBL CSL_BIBLIOGRAPHY`)
            let mut stripped = rest.trim();
            if let Some(rnd_pos) = stripped.rfind(" RND") {
                stripped = stripped[..rnd_pos].trim_end();
            }
            if let Some(before) = strip_ascii_suffix_ci(stripped, "CSL_BIBLIOGRAPHY") {
                stripped = before.trim();
            }
            if stripped.is_empty() {
                Some(ParsedFieldCode::Bibl(BibliographyData::default()))
            } else {
                None
            }
        }
    }
}

pub fn parse_field_code(code: &str) -> Option<ParsedFieldCode> {
    let (kind, rest) = classify_full_field_code(code)?;
    parse_classified_field(kind, rest)
}

/// Parse a wire field code (as returned by `Document.cursorInField` or `Document.getFields`),
/// accepting both stripped (`ITEM CSL_CITATION {...}`) and full (`ADDIN ZOTERO_ITEM ...`) forms
/// without ever double-prefixing.
fn parse_wire_field_code(wire_code: &str) -> Option<ParsedFieldCode> {
    let c = strip_word_switches(wire_code.trim());
    let inner = strip_addin_zotero_prefix(c);
    let (kind, rest) = classify_inner_field_code(inner)?;
    parse_classified_field(kind, rest)
}

/// Whether two field codes say the same: the same words around the same JSON, whatever its key order (Zotero's plugin,
/// the sidebar and this module order the same data differently). Writing such a code again changes nothing.
fn same_code(a: &str, b: &str) -> bool {
    fn parts(code: &str) -> Option<(&str, Value, &str)> {
        let (from, to) = (code.find('{')?, code.rfind('}')?);
        let data = serde_json::from_str(code.get(from..=to)?).ok()?;
        Some((&code[..from], data, &code[to + 1..]))
    }
    a == b || matches!((parts(a), parts(b)), (Some(x), Some(y)) if x == y)
}

fn format_prefixed_json<T: Serialize>(prefix: &str, data: &T, suffix: &str) -> String {
    let json = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_owned());
    let mut out = String::with_capacity(prefix.len() + json.len() + suffix.len());
    out.push_str(prefix);
    out.push_str(&json);
    out.push_str(suffix);
    out
}

pub fn build_item_code(data: &CitationData) -> String {
    format_prefixed_json("ADDIN ZOTERO_ITEM CSL_CITATION ", data, "")
}

pub fn build_bibl_code(data: &BibliographyData) -> String {
    format_prefixed_json("ADDIN ZOTERO_BIBL ", data, " CSL_BIBLIOGRAPHY")
}

fn cited_item_key(ci: &CitationItem) -> String {
    let first_uri = ci
        .uris
        .first()
        .cloned()
        .unwrap_or_else(|| format!("id:{}", match &ci.id {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }));
    json!([
        first_uri,
        ci.locator.as_deref().unwrap_or(""),
        ci.label.as_deref().unwrap_or(""),
        ci.prefix.as_deref().unwrap_or(""),
        ci.suffix.as_deref().unwrap_or(""),
        ci.suppress_author == Some(true),
        ci.author_only == Some(true)
    ])
    .to_string()
}

pub fn merge_citation_data(first: &CitationData, others: &[&CitationData]) -> CitationData {
    let total_items = first.citation_items.len()
        + others
            .iter()
            .map(|c| c.citation_items.len())
            .sum::<usize>();
    let mut seen = BTreeSet::new();
    let mut items = Vec::with_capacity(total_items);
    for ci in first
        .citation_items
        .iter()
        .chain(others.iter().flat_map(|c| c.citation_items.iter()))
    {
        let k = cited_item_key(ci);
        if seen.insert(k) {
            items.push(ci.clone());
        }
    }
    let mut out = first.clone();
    out.citation_items = items;
    out
}

pub fn split_citation_data(data: &CitationData) -> Vec<CitationData> {
    data.citation_items
        .iter()
        .map(|ci| {
            let mut props = data.properties.clone();
            props.custom = None;
            props.dont_update = None;
            props.formatted_citation = Some(String::new());
            props.plain_citation = Some(String::new());
            CitationData {
                citation_id: new_citation_id(),
                properties: props,
                citation_items: vec![ci.clone()],
                schema: data.schema.clone(),
                extra: data.extra.clone(),
            }
        })
        .collect()
}

pub fn prepare_for_editing(props: &CitationProperties) -> CitationProperties {
    let mut out = props.clone();
    out.dont_update = None;
    out.formatted_citation = Some(String::new());
    out.plain_citation = Some(String::new());
    out
}

fn norm_text(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn is_hand_edited(props: &CitationProperties, field_text: &str) -> bool {
    let Some(plain) = props.plain_citation.as_deref().filter(|s| !s.is_empty()) else {
        return false;
    };
    !shows_text(field_text, plain)
}

/// Whether a field that reads `shown` still holds the text `written` to it. Word returns text formatted
/// as All Caps in capitals, so that is not a change.
fn shows_text(shown: &str, written: &str) -> bool {
    let (shown, written) = (norm_text(shown), norm_text(written));
    shown == written
        || (!shown.chars().any(|c| c.is_lowercase() && c != 'ß')
            && shown.to_uppercase() == written.to_uppercase())
}

pub fn item_uri(base: &str, key: &str) -> String {
    format!("{}/items/{key}", base.trim_end_matches('/'))
}

pub fn uri_to_key(uri: &str) -> Option<String> {
    let t = uri.trim();
    let rest = t
        .strip_prefix("https://")
        .or_else(|| t.strip_prefix("http://"))?;
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let after_host = rest.strip_prefix("zotero.org/")?;
    let path = after_host.trim_end_matches('/');
    let segs: Vec<&str> = path.split('/').collect();
    let key = match segs.as_slice() {
        ["users", "local", _, "items", k] => *k,
        ["users", _, "items", k] => *k,
        ["groups", _, "items", k] => *k,
        _ => return None,
    };
    if key.len() == 8 && key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(key.to_ascii_uppercase())
    } else {
        None
    }
}

pub fn keys_of_citation_item(ci: &CitationItem) -> Vec<String> {
    let mut out = Vec::with_capacity(ci.uris.len());
    for u in &ci.uris {
        if let Some(k) = uri_to_key(u)
            && !out.contains(&k)
        {
            out.push(k);
        }
    }
    out
}

pub fn numeric_id(key: &str) -> u64 {
    let mut h: u32 = 2166136261;
    for b in key.encode_utf16() {
        h ^= u32::from(b);
        h = h.wrapping_mul(16777619);
    }
    u64::from(h % 2_147_483_000) + 1
}

// -----------------------------------------------------------------------------
// Document preferences (XML + JSON)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocPrefs {
    pub style_id: String,
    pub locale: String,
    pub session_id: String,
    pub has_bibliography: bool,
    pub bibliography_style_has_been_set: bool,
    pub field_type: String,
    pub note_type: i64,
    pub automatic_journal_abbreviations: bool,
    pub delay_citation_updates: bool,
    pub dont_ask_delay_citation_updates: bool,
    pub extra_prefs: BTreeMap<String, String>,
}

pub fn style_id_to_url(id: &str) -> String {
    if id.starts_with("http://") || id.starts_with("https://") {
        id.to_owned()
    } else {
        format!("{ZOTERO_STYLE_PREFIX}{id}")
    }
}

pub fn style_url_to_id(url: &str) -> String {
    url.strip_prefix(ZOTERO_STYLE_PREFIX)
        .unwrap_or(url)
        .to_owned()
}

pub fn default_prefs(style_id: &str, locale: &str) -> DocPrefs {
    DocPrefs {
        style_id: style_id_to_url(style_id),
        locale: locale.to_owned(),
        session_id: random_id(8),
        has_bibliography: false,
        bibliography_style_has_been_set: false,
        field_type: "Field".to_owned(),
        note_type: 0,
        automatic_journal_abbreviations: false,
        delay_citation_updates: false,
        dont_ask_delay_citation_updates: false,
        extra_prefs: BTreeMap::new(),
    }
}

fn xml_attr_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml_attr_unesc(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parse_xml_attr(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let mut from = 0usize;
    while let Some(rel) = attrs[from..].find(&needle) {
        let idx = from + rel;
        let prev_ok = idx == 0
            || attrs[..idx]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if prev_ok {
            let start = idx + needle.len();
            if let Some(end_rel) = attrs[start..].find('"') {
                return Some(xml_attr_unesc(&attrs[start..start + end_rel]));
            }
        }
        from = idx + needle.len();
    }
    None
}

fn find_open_tag_attrs<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let pat = format!("<{tag}");
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = xml[pos..].find(&pat) {
        let start = pos + rel;
        let after = start + pat.len();
        if after < xml.len() {
            let nb = xml.as_bytes()[after];
            if nb == b'>' || nb == b'/' || nb.is_ascii_whitespace() {
                if let Some(gt_rel) = xml[after..].find('>') {
                    let raw = &xml[after..after + gt_rel];
                    let attrs = raw.strip_suffix('/').unwrap_or(raw);
                    out.push(attrs);
                    pos = after + gt_rel + 1;
                    continue;
                }
            }
        }
        pos = after;
    }
    out
}

fn parse_prefs_json(text: &str) -> Option<DocPrefs> {
    let j: Value = serde_json::from_str(text).ok()?;
    let style = j.get("style")?.as_object()?;
    let p = j.get("prefs").and_then(Value::as_object);
    let mut prefs = DocPrefs {
        style_id: style
            .get("styleID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        locale: style
            .get("locale")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        session_id: j
            .get("sessionID")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| random_id(8)),
        has_bibliography: style
            .get("hasBibliography")
            .is_some_and(|v| v == &Value::Bool(true) || v.as_i64().unwrap_or(0) != 0),
        bibliography_style_has_been_set: style
            .get("bibliographyStyleHasBeenSet")
            .is_some_and(|v| v == &Value::Bool(true) || v.as_i64().unwrap_or(0) != 0),
        field_type: p
            .and_then(|m| m.get("fieldType"))
            .and_then(Value::as_str)
            .unwrap_or("Field")
            .to_owned(),
        note_type: p
            .and_then(|m| m.get("noteType"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        automatic_journal_abbreviations: p
            .and_then(|m| m.get("automaticJournalAbbreviations"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        delay_citation_updates: p
            .and_then(|m| m.get("delayCitationUpdates"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        dont_ask_delay_citation_updates: p
            .and_then(|m| m.get("dontAskDelayCitationUpdates"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        extra_prefs: BTreeMap::new(),
    };
    if let Some(m) = p {
        for (k, v) in m {
            if matches!(
                k.as_str(),
                "fieldType"
                    | "noteType"
                    | "automaticJournalAbbreviations"
                    | "delayCitationUpdates"
                    | "dontAskDelayCitationUpdates"
            ) {
                continue;
            }
            let s = match v {
                Value::String(st) => st.clone(),
                other => other.to_string(),
            };
            prefs.extra_prefs.insert(k.clone(), s);
        }
    }
    Some(prefs)
}

pub fn parse_prefs_xml(xml: Option<&str>) -> Option<DocPrefs> {
    let xml = xml?;
    if xml.trim_start().starts_with('{') {
        return parse_prefs_json(xml);
    }
    if find_open_tag_attrs(xml, "data").is_empty() {
        return None;
    }
    let style_attrs = *find_open_tag_attrs(xml, "style").first()?;
    let session_id = find_open_tag_attrs(xml, "session")
        .first()
        .and_then(|a| parse_xml_attr(a, "id"))
        .unwrap_or_else(|| random_id(8));
    let bool_attr = |v: Option<String>| matches!(v.as_deref(), Some("1" | "true"));
    let mut prefs = DocPrefs {
        style_id: parse_xml_attr(style_attrs, "id").unwrap_or_default(),
        locale: parse_xml_attr(style_attrs, "locale").unwrap_or_default(),
        session_id,
        has_bibliography: bool_attr(parse_xml_attr(style_attrs, "hasBibliography")),
        bibliography_style_has_been_set: bool_attr(parse_xml_attr(
            style_attrs,
            "bibliographyStyleHasBeenSet",
        )),
        field_type: "Field".to_owned(),
        note_type: 0,
        automatic_journal_abbreviations: false,
        delay_citation_updates: false,
        dont_ask_delay_citation_updates: false,
        extra_prefs: BTreeMap::new(),
    };
    for pa in find_open_tag_attrs(xml, "pref") {
        let Some(name) = parse_xml_attr(pa, "name") else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let value = parse_xml_attr(pa, "value").unwrap_or_default();
        match name.as_str() {
            "fieldType" => prefs.field_type = value,
            "noteType" => prefs.note_type = value.parse::<i64>().unwrap_or(0),
            "automaticJournalAbbreviations" => {
                prefs.automatic_journal_abbreviations = value == "1" || value == "true"
            }
            "delayCitationUpdates" => {
                prefs.delay_citation_updates = value == "1" || value == "true"
            }
            "dontAskDelayCitationUpdates" => {
                prefs.dont_ask_delay_citation_updates = value == "1" || value == "true"
            }
            _ => {
                prefs.extra_prefs.insert(name, value);
            }
        }
    }
    Some(prefs)
}

pub fn build_prefs_xml(p: &DocPrefs, zotero_version: Option<&str>) -> String {
    let ver = zotero_version.unwrap_or("7.0.11");
    let mut extra = String::new();
    if p.delay_citation_updates {
        extra.push_str("<pref name=\"delayCitationUpdates\" value=\"true\"/>");
    }
    if p.dont_ask_delay_citation_updates {
        extra.push_str("<pref name=\"dontAskDelayCitationUpdates\" value=\"true\"/>");
    }
    for (k, v) in &p.extra_prefs {
        extra.push_str(&format!(
            "<pref name=\"{}\" value=\"{}\"/>",
            xml_attr_esc(k),
            xml_attr_esc(v)
        ));
    }
    let locale_attr = if p.locale.is_empty() {
        String::new()
    } else {
        format!(" locale=\"{}\"", xml_attr_esc(&p.locale))
    };
    format!(
        "<data data-version=\"3\" zotero-version=\"{ver}\"><session id=\"{}\"/><style id=\"{}\"{locale_attr} hasBibliography=\"{}\" bibliographyStyleHasBeenSet=\"{}\"/><prefs><pref name=\"fieldType\" value=\"{}\"/><pref name=\"automaticJournalAbbreviations\" value=\"{}\"/><pref name=\"noteType\" value=\"{}\"/>{extra}</prefs></data>",
        xml_attr_esc(&p.session_id),
        xml_attr_esc(&p.style_id),
        if p.has_bibliography { 1 } else { 0 },
        if p.bibliography_style_has_been_set { 1 } else { 0 },
        xml_attr_esc(&p.field_type),
        p.automatic_journal_abbreviations,
        p.note_type
    )
}

// -----------------------------------------------------------------------------
// Runs, HTML, RTF (docfields.ts)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub t: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub i: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sup: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sc: Option<u8>,
}

impl Run {
    fn same_style(&self, other: &Run) -> bool {
        self.i == other.i
            && self.b == other.b
            && self.sup == other.sup
            && self.sub == other.sub
            && self.sc == other.sc
    }
}

pub fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'&'
            && let Some(rel) = b[i..(i + 34).min(b.len())].iter().position(|&c| c == b';')
        {
            let e = &s[i + 1..i + rel];
            if let Some(hex) = e.strip_prefix("#x").or_else(|| e.strip_prefix("#X"))
                && !hex.is_empty()
                && hex.bytes().all(|c| c.is_ascii_hexdigit())
                && let Ok(cp) = u32::from_str_radix(hex, 16)
            {
                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                i += rel + 1;
                continue;
            }
            if let Some(dec) = e.strip_prefix('#')
                && !dec.is_empty()
                && dec.bytes().all(|c| c.is_ascii_digit())
                && let Ok(cp) = dec.parse::<u32>()
            {
                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                i += rel + 1;
                continue;
            }
            let named = match e.to_ascii_lowercase().as_str() {
                "amp" => Some("&"),
                "lt" => Some("<"),
                "gt" => Some(">"),
                "quot" => Some("\""),
                "apos" => Some("'"),
                "nbsp" => Some("\u{00A0}"),
                "ndash" => Some("–"),
                "mdash" => Some("—"),
                _ => None,
            };
            if let Some(rep) = named {
                out.push_str(rep);
                i += rel + 1;
                continue;
            }
        }
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collapse_html_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if matches!(ch, '\r' | '\n') {
            while out.chars().next_back().is_some_and(char::is_whitespace) {
                out.pop();
            }
            out.push(' ');
            while let Some(&(_, next_ch)) = chars.peek() {
                if next_ch.is_whitespace() {
                    chars.next();
                } else {
                    break;
                }
            }
        } else {
            let _ = idx;
            out.push(ch);
        }
    }
    out
}

pub fn html_to_runs(html: &str) -> Vec<Run> {
    #[derive(Default, Clone)]
    struct Frame {
        tag: String,
        i: Option<u8>,
        b: Option<u8>,
        sup: Option<u8>,
        sub: Option<u8>,
        sc: Option<u8>,
        margin: bool,
    }
    if html.is_empty() {
        return Vec::new();
    }
    let mut runs: Vec<Run> = Vec::with_capacity(4);
    let mut stack: Vec<Frame> = Vec::with_capacity(4);
    let push_text = |runs: &mut Vec<Run>, stack: &[Frame], t: String| {
        if t.is_empty() {
            return;
        }
        let mut cur = Run {
            t,
            ..Default::default()
        };
        for f in stack {
            if f.i.is_some() {
                cur.i = Some(1);
            }
            if f.b.is_some() {
                cur.b = Some(1);
            }
            if f.sup.is_some() {
                cur.sup = Some(1);
            }
            if f.sub.is_some() {
                cur.sub = Some(1);
            }
            if f.sc.is_some() {
                cur.sc = Some(1);
            }
        }
        if let Some(last) = runs.last_mut()
            && last.same_style(&cur)
        {
            last.t.push_str(&cur.t);
        } else {
            runs.push(cur);
        }
    };

    let mut pos = 0usize;
    while pos < html.len() {
        if html.as_bytes()[pos] == b'<' {
            let rest = &html[pos + 1..];
            let is_tag_start = rest
                .chars()
                .next()
                .is_some_and(|c| c == '/' || c.is_ascii_alphabetic());
            if is_tag_start && let Some(gt_rel) = rest.find('>') {
                let tok = &html[pos..pos + 1 + gt_rel + 1];
                pos += 1 + gt_rel + 1;
                let close = tok.as_bytes()[1] == b'/';
                let name_start = if close { 2 } else { 1 };
                let name: String = tok[name_start..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if name == "br" {
                    push_text(&mut runs, &stack, "\n".to_owned());
                    continue;
                }
                if close {
                    if let Some(k) = stack.iter().rposition(|f| f.tag == name) {
                        let f = stack.remove(k);
                        if f.margin {
                            push_text(&mut runs, &stack, "\t".to_owned());
                        }
                    }
                    continue;
                }
                let tok_low = tok.to_ascii_lowercase();
                let mut f = Frame {
                    tag: name.clone(),
                    ..Default::default()
                };
                match name.as_str() {
                    "i" | "em" => f.i = Some(1),
                    "b" | "strong" => f.b = Some(1),
                    "sup" => f.sup = Some(1),
                    "sub" => f.sub = Some(1),
                    "span" => {
                        if tok_low.contains("font-variant:") && tok_low.contains("small-caps") {
                            f.sc = Some(1);
                        } else if tok_low.contains("font-style:") && tok_low.contains("italic") {
                            f.i = Some(1);
                        } else if tok_low.contains("font-weight:") && tok_low.contains("bold") {
                            f.b = Some(1);
                        }
                    }
                    "div" => {
                        if tok_low.contains("csl-left-margin") {
                            f.margin = true;
                        }
                    }
                    _ => {}
                }
                stack.push(f);
                continue;
            }
            push_text(&mut runs, &stack, "<".to_owned());
            pos += 1;
        } else {
            let next_lt = html[pos..].find('<').unwrap_or(html.len() - pos);
            let txt = decode_entities(&collapse_html_newlines(&html[pos..pos + next_lt]));
            push_text(&mut runs, &stack, txt);
            pos += next_lt;
        }
    }
    runs
}

pub fn runs_to_plain(runs: &[Run]) -> String {
    let cap: usize = runs.iter().map(|r| r.t.len()).sum();
    let mut out = String::with_capacity(cap);
    for r in runs {
        out.push_str(&r.t);
    }
    out
}

/// True when `runs` carries inline formatting or control whitespace that requires
/// rich-text (`isRich = true`, RTF/HTML) handling on `Field.setText`.
pub fn runs_need_rich(runs: &[Run]) -> bool {
    runs.iter().any(|r| {
        r.i == Some(1)
            || r.b == Some(1)
            || r.sup == Some(1)
            || r.sub == Some(1)
            || r.sc == Some(1)
            || r.t.contains(['\n', '\r', '\t'])
    })
}

pub fn runs_to_rtf(runs: &[Run]) -> String {
    let total_len: usize = runs.iter().map(|r| r.t.len()).sum();
    let mut out = String::with_capacity(total_len + runs.len() * 16);
    for r in runs {
        let mut s = String::with_capacity(r.t.len() + 16);
        for ch in r.t.chars() {
            let cp = ch as u32;
            if ch == '\\' {
                s.push_str("\\\\");
            } else if ch == '{' {
                s.push_str("\\{");
            } else if ch == '}' {
                s.push_str("\\}");
            } else if ch == '\n' || ch == '\r' {
                s.push_str("\\\n");
            } else if ch == '\t' {
                s.push_str("\\tab{}");
            } else if cp > 127 {
                let mut units = [0u16; 2];
                let encoded = ch.encode_utf16(&mut units);
                for &u in encoded.iter() {
                    let signed = u as i16;
                    s.push_str(&format!("\\uc0\\u{signed}{{}}"));
                }
            } else {
                s.push(ch);
            }
        }
        if r.sup == Some(1) {
            s = format!("\\super {s}\\nosupersub{{}}");
        }
        if r.sub == Some(1) {
            s = format!("\\sub {s}\\nosupersub{{}}");
        }
        if r.i == Some(1) {
            s = format!("{{\\i{{}}{s}}}");
        }
        if r.b == Some(1) {
            s = format!("{{\\b{{}}{s}}}");
        }
        if r.sc == Some(1) {
            s = format!("{{\\scaps{{}}{s}}}");
        }
        out.push_str(&s);
    }
    out
}

pub fn rtf_to_runs(rtf: &str) -> Vec<Run> {
    let mut s = rtf;
    let mut wrapped = false;
    if let Some(after) = s.strip_prefix("{\\rtf") {
        wrapped = true;
        let skip_digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let after_digits = &after[skip_digits..];
        s = after_digits.trim_start();
    }
    if wrapped && let Some(stripped) = s.strip_suffix('}') {
        s = stripped;
    }

    let mut runs: Vec<Run> = Vec::new();
    let mut stack: Vec<Run> = Vec::new();
    let mut cur = Run::default();
    let mut pending_high: Option<u16> = None;

    let add = |runs: &mut Vec<Run>, cur: &Run, t: String| {
        if t.is_empty() {
            return;
        }
        if let Some(last) = runs.last_mut()
            && last.same_style(cur)
        {
            last.t.push_str(&t);
        } else {
            let mut next = cur.clone();
            next.t = t;
            runs.push(next);
        }
    };

    let bytes = s.as_bytes();
    let mut p = 0usize;
    while p < bytes.len() {
        let ch = bytes[p];
        if ch == b'{' {
            stack.push(cur.clone());
            p += 1;
        } else if ch == b'}' {
            cur = stack.pop().unwrap_or_default();
            p += 1;
        } else if ch == b'\\' {
            if p + 1 >= bytes.len() {
                break;
            }
            let next = bytes[p + 1];
            if matches!(next, b'\\' | b'{' | b'}') {
                add(&mut runs, &cur, (next as char).to_string());
                p += 2;
            } else if next == b'\n' || next == b'\r' {
                add(&mut runs, &cur, "\n".to_owned());
                p += if next == b'\r' && p + 2 < bytes.len() && bytes[p + 2] == b'\n' {
                    3
                } else {
                    2
                };
            } else if next.is_ascii_alphabetic() {
                let mut w_end = p + 1;
                while w_end < bytes.len() && bytes[w_end].is_ascii_alphabetic() {
                    w_end += 1;
                }
                let word = &s[p + 1..w_end];
                let mut n_end = w_end;
                if n_end < bytes.len() && bytes[n_end] == b'-' {
                    n_end += 1;
                }
                while n_end < bytes.len() && bytes[n_end].is_ascii_digit() {
                    n_end += 1;
                }
                let num_str = &s[w_end..n_end];
                let has_num = !num_str.is_empty() && num_str != "-";
                let mut end = if has_num { n_end } else { w_end };
                if end < bytes.len() && bytes[end] == b' ' {
                    end += 1;
                }
                p = end;
                match word {
                    "i" => cur.i = Some(1),
                    "b" => cur.b = Some(1),
                    "scaps" => cur.sc = Some(1),
                    "super" => {
                        cur.sup = Some(1);
                        cur.sub = None;
                    }
                    "sub" => {
                        cur.sub = Some(1);
                        cur.sup = None;
                    }
                    "nosupersub" => {
                        cur.sup = None;
                        cur.sub = None;
                    }
                    "tab" => add(&mut runs, &cur, "\t".to_owned()),
                    "u" if has_num => {
                        if let Ok(mut n) = num_str.parse::<i32>() {
                            if n < 0 {
                                n += 65536;
                            }
                            let u = n as u16;
                            if (0xD800..=0xDBFF).contains(&u) {
                                pending_high = Some(u);
                            } else if (0xDC00..=0xDFFF).contains(&u)
                                && let Some(hi) = pending_high.take()
                            {
                                let decoded = String::from_utf16_lossy(&[hi, u]);
                                add(&mut runs, &cur, decoded);
                            } else {
                                pending_high = None;
                                let decoded = String::from_utf16_lossy(&[u]);
                                add(&mut runs, &cur, decoded);
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                p += 1;
            }
        } else {
            let mut q = p;
            while q < bytes.len() && !matches!(bytes[q], b'{' | b'}' | b'\\') {
                let c_len = s[q..].chars().next().map(char::len_utf8).unwrap_or(1);
                q += c_len;
            }
            let chunk = s[p..q].replace("\r\n", " ").replace('\n', " ");
            add(&mut runs, &cur, chunk);
            p = q;
        }
    }
    runs
}

pub fn rtf_to_plain(rtf: &str) -> String {
    runs_to_plain(&rtf_to_runs(rtf))
}

pub fn rich_to_runs(s: &str) -> Vec<Run> {
    let is_rtf = s.contains("{\\")
        || [
            "\\i",
            "\\b",
            "\\super",
            "\\sub",
            "\\scaps",
            "\\nosupersub",
            "\\uc",
            "\\u",
            "\\tab",
        ]
        .iter()
        .any(|kw| {
            if let Some(pos) = s.find(kw) {
                let after = &s[pos + kw.len()..];
                after
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphabetic())
            } else {
                false
            }
        });
    if is_rtf {
        return rtf_to_runs(s);
    }
    if let Some(lt) = s.find('<') {
        let rest = &s[lt + 1..];
        let tag_start = rest.strip_prefix('/').unwrap_or(rest);
        if tag_start.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && rest.contains('>')
        {
            return html_to_runs(s);
        }
    }
    if s.is_empty() {
        Vec::new()
    } else {
        vec![Run {
            t: s.to_owned(),
            ..Default::default()
        }]
    }
}

pub fn runs_to_html(runs: &[Run]) -> String {
    let esc = |t: &str| {
        t.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('\r', "<br>")
            .replace('\n', "<br>")
    };
    let total_len: usize = runs.iter().map(|r| r.t.len()).sum();
    let mut out = String::with_capacity(total_len + runs.len() * 16);
    for r in runs {
        let mut h = esc(&r.t);
        if r.sc == Some(1) {
            h = format!("<span style=\"font-variant:small-caps\">{h}</span>");
        }
        if r.sup == Some(1) {
            h = format!("<sup>{h}</sup>");
        }
        if r.sub == Some(1) {
            h = format!("<sub>{h}</sub>");
        }
        if r.b == Some(1) {
            h = format!("<b>{h}</b>");
        }
        if r.i == Some(1) {
            h = format!("<i>{h}</i>");
        }
        out.push_str(&h);
    }
    out
}

// -----------------------------------------------------------------------------
// Library & formatter abstractions
// -----------------------------------------------------------------------------

pub fn hash_id(s: &str) -> String {
    let mut h: u32 = 5381;
    for u in s.encode_utf16() {
        h = h.wrapping_shl(5).wrapping_add(h).wrapping_add(u32::from(u));
    }
    let mut n = h;
    if n == 0 {
        return "emb0".to_owned();
    }
    let mut chars = Vec::new();
    while n > 0 {
        let d = (n % 36) as u8;
        chars.push(if d < 10 { b'0' + d } else { b'a' + (d - 10) });
        n /= 36;
    }
    chars.reverse();
    format!("emb{}", String::from_utf8(chars).unwrap_or_default())
}

pub struct ResolvedCitedItem {
    pub csl_id: String,
    pub csl: Map<String, Value>,
    pub key: Option<String>,
}

pub struct IntegrationLibrary {
    pub uri_base: String,
    /// Per-transaction cache mapping item key -> `Some(csl_map)` or `None` (missing/deleted),
    /// populated in bulk by [`IntegrationLibrary::prefetch_keys`] or lazily on lookup.
    csl_cache: std::cell::RefCell<BTreeMap<String, Option<Map<String, Value>>>>,
}

impl IntegrationLibrary {
    pub fn new(db: &dyn SqlBackend) -> Self {
        let k = db
            .query_rows("SELECT value FROM meta WHERE name = 'library_key'", &[])
            .ok()
            .and_then(|rows| rows.first().and_then(|r| r.get_str("value").map(str::to_owned)))
            .unwrap_or_else(|| "znlocal0".to_owned());
        Self {
            uri_base: format!("http://zotero.org/users/local/{k}"),
            csl_cache: std::cell::RefCell::new(BTreeMap::new()),
        }
    }

    /// Batch-fetch and convert all uncached item keys in chunked `IN (...)` queries so
    /// multi-citation refreshes avoid N+1 SQLite queries and redundant `item_to_csl` work.
    pub fn prefetch_keys(
        &self,
        db: &dyn SqlBackend,
        keys: impl IntoIterator<Item = String>,
    ) -> CoreResult<()> {
        let mut cache = self.csl_cache.borrow_mut();
        let mut missing: Vec<String> = Vec::new();
        let mut seen = BTreeSet::new();
        for k in keys {
            if !k.is_empty() && !cache.contains_key(&k) && seen.insert(k.clone()) {
                missing.push(k);
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        for chunk in missing.chunks(500) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!("SELECT key, data, deleted FROM items WHERE key IN ({placeholders})");
            let params: Vec<zn_base::traits::SqlValue> = chunk
                .iter()
                .map(|k| zn_base::traits::SqlValue::Text(k.clone()))
                .collect();
            let rows = db.query_rows(&sql, &params)?;
            let mut found = BTreeSet::new();
            for row in rows {
                let Some(key) = row.get_str("key").map(str::to_owned) else {
                    continue;
                };
                found.insert(key.clone());
                if row.get_i64("deleted").unwrap_or(0) != 0 {
                    cache.insert(key, None);
                    continue;
                }
                let mut val: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("key".into(), Value::String(key.clone()));
                }
                cache.insert(key, Some(item_to_csl(&val)));
            }
            for k in chunk {
                if !found.contains(k) {
                    cache.insert(k.clone(), None);
                }
            }
        }
        Ok(())
    }

    pub fn get(&self, db: &dyn SqlBackend, key: &str) -> CoreResult<Option<Value>> {
        let rows = db.query_rows(
            "SELECT key, data, deleted FROM items WHERE key = ?",
            &[zn_base::traits::SqlValue::Text(key.to_owned())],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        if row.get_i64("deleted").unwrap_or(0) != 0 {
            return Ok(None);
        }
        let mut val: Value = serde_json::from_str(row.get_str("data").unwrap_or("{}"))?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "key".into(),
                Value::String(row.get_str("key").unwrap_or(key).to_owned()),
            );
        }
        Ok(Some(val))
    }

    pub fn resolve(
        &self,
        db: &dyn SqlBackend,
        ci: &CitationItem,
    ) -> CoreResult<Option<ResolvedCitedItem>> {
        for k in keys_of_citation_item(ci) {
            if let Some(cached) = self.csl_cache.borrow().get(&k).cloned() {
                if let Some(csl) = cached {
                    return Ok(Some(ResolvedCitedItem {
                        csl_id: k.clone(),
                        csl,
                        key: Some(k),
                    }));
                }
                continue;
            }
            if let Some(d) = self.get(db, &k)? {
                let csl = item_to_csl(&d);
                self.csl_cache
                    .borrow_mut()
                    .insert(k.clone(), Some(csl.clone()));
                return Ok(Some(ResolvedCitedItem {
                    csl_id: k.clone(),
                    csl,
                    key: Some(k),
                }));
            } else {
                self.csl_cache.borrow_mut().insert(k, None);
            }
        }
        if let Some(ref item_data) = ci.item_data {
            let seed = ci
                .uris
                .first()
                .cloned()
                .unwrap_or_else(|| {
                    item_data
                        .get("title")
                        .cloned()
                        .unwrap_or_else(|| ci.id.clone())
                        .to_string()
                });
            let id = hash_id(&seed);
            let mut csl = item_data.clone();
            csl.insert("id".into(), Value::String(id.clone()));
            return Ok(Some(ResolvedCitedItem {
                csl_id: id,
                csl,
                key: None,
            }));
        }
        Ok(None)
    }
}

#[derive(Debug, Clone)]
pub struct StyleInfo {
    pub xml: String,
    pub default_locale: Option<String>,
    pub xclass: String, // "note" or "in-text"
    pub title: String,
    pub has_bibliography: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocCitationItemInput {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(rename = "suppress-author", skip_serializing_if = "Option::is_none")]
    pub suppress_author: Option<bool>,
    #[serde(rename = "author-only", skip_serializing_if = "Option::is_none")]
    pub author_only: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocCitationInput {
    #[serde(rename = "citationID")]
    pub citation_id: String,
    pub note_index: usize,
    pub items: Vec<DocCitationItemInput>,
    pub unsorted: bool,
}

#[derive(Debug, Clone)]
pub struct FormattedBibEntry {
    pub ids: Vec<String>,
    pub runs: Vec<Run>,
    pub default_runs: Vec<Run>,
    pub omitted: bool,
    pub custom: bool,
}

#[derive(Debug, Clone)]
pub struct FormattedBibliography {
    pub all: Vec<FormattedBibEntry>,
    pub layout: BibliographyLayout,
}

/// How a citation style sets the paragraphs of its reference list.
#[derive(Debug, Clone, PartialEq)]
pub struct BibliographyLayout {
    pub hanging: bool,
    /// Where the lines after the number of an entry begin.
    pub second_field_align: Option<SecondFieldAlign>,
    /// In lines.
    pub line_spacing: f64,
    /// In lines.
    pub entry_spacing: f64,
    /// The characters of the longest number.
    pub max_offset: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondFieldAlign {
    /// Under the text of the entry.
    Flush,
    /// At the margin, with the number in front of it.
    Margin,
}

impl Default for BibliographyLayout {
    fn default() -> Self {
        Self {
            hanging: false,
            second_field_align: None,
            line_spacing: 1.0,
            entry_spacing: 1.0,
            max_offset: 0,
        }
    }
}

impl BibliographyLayout {
    /// The arguments of `Document.setBibliographyStyle` after the document, in twips: indent of the first line, indent,
    /// line spacing, space after an entry, tab stops and their number. The same values as Zotero's.
    fn style_arguments(&self) -> [Value; 6] {
        const LINE: f64 = 240.0;
        const HALF_INCH: i64 = 720;
        let number_width = 24 + 120 * self.max_offset;
        let (first_line, indent, tab) = match (self.hanging, self.second_field_align) {
            (true, _) => (-HALF_INCH, HALF_INCH, None),
            (false, Some(SecondFieldAlign::Flush)) => (-number_width, number_width, Some(number_width)),
            (false, Some(SecondFieldAlign::Margin)) => (-number_width, 0, Some(0)),
            (false, None) => (0, 0, None),
        };
        [
            Value::from(first_line),
            Value::from(indent),
            Value::from((LINE * self.line_spacing) as i64),
            Value::from((LINE * self.entry_spacing) as i64),
            Value::from(tab.into_iter().collect::<Vec<i64>>()),
            Value::from(i64::from(tab.is_some())),
        ]
    }
}

#[derive(Debug, Clone, Default)]
pub struct FormatDocumentOutput {
    pub citations: BTreeMap<String, Vec<Run>>,
    pub bibliography: Option<FormattedBibliography>,
}

pub trait IntegrationFormatter {
    fn quick_copy_settings(&self, db: &dyn SqlBackend) -> (String, String);
    fn resolve_style(&self, style_id: &str) -> CoreResult<StyleInfo>;
    fn format_document(
        &self,
        doc_id: &str,
        style_id: &str,
        locale: &str,
        citations: &[DocCitationInput],
        csl_by_id: &BTreeMap<String, Map<String, Value>>,
        uncited: &[String],
        omitted: &[String],
        custom: &BTreeMap<String, Vec<Run>>,
    ) -> CoreResult<FormatDocumentOutput>;
    fn format_single(
        &self,
        style_id: &str,
        locale: &str,
        citation: &DocCitationInput,
        csl_by_id: &BTreeMap<String, Map<String, Value>>,
    ) -> CoreResult<Vec<Run>>;
}

// -----------------------------------------------------------------------------
// Dialog DTOs & UI trait
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationDialogItem {
    pub key: Option<String>,
    pub title: String,
    pub creators: String,
    pub year: String,
    pub locator: String,
    pub label: String,
    pub prefix: String,
    pub suffix: String,
    pub suppress_author: bool,
    pub author_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationDialog {
    pub is_note: bool,
    pub items: Vec<CitationDialogItem>,
    pub unsorted: bool,
    pub style: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationChoiceItem {
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub existing: Option<usize>,
    #[serde(default)]
    pub locator: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub suffix: Option<String>,
    #[serde(default)]
    pub suppress_author: Option<bool>,
    #[serde(default)]
    pub author_only: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationChoice {
    #[serde(default)]
    pub items: Vec<CitationChoiceItem>,
    #[serde(default)]
    pub unsorted: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BibliographyDialogEntry {
    pub id: String,
    pub key: Option<String>,
    pub text: String,
    pub default_text: String,
    pub cited: bool,
    pub uncited: bool,
    pub omitted: bool,
    pub custom: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BibliographyDialog {
    pub entries: Vec<BibliographyDialogEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BibliographyChoice {
    #[serde(default)]
    pub omitted: Vec<String>,
    #[serde(default)]
    pub uncited: Vec<String>,
    #[serde(default)]
    pub custom: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocPrefsDialog {
    pub style: String,
    pub locale: String,
    pub note_type: i64,
    pub field_type: String,
    pub supported_notes: Vec<String>,
    pub delay_citation_updates: bool,
    pub automatic_journal_abbreviations: bool,
    pub is_new: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocPrefsChoice {
    pub style: String,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub note_type: Option<i64>,
    #[serde(default)]
    pub field_type: Option<String>,
    #[serde(default)]
    pub delay_citation_updates: Option<bool>,
    #[serde(default)]
    pub automatic_journal_abbreviations: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DialogKind {
    Citation,
    Bibliography,
    DocPrefs,
}

pub trait IntegrationUi {
    fn citation(&mut self, req: &CitationDialog) -> Option<CitationChoice>;
    fn bibliography(&mut self, req: &BibliographyDialog) -> Option<BibliographyChoice>;
    fn doc_prefs(&mut self, req: &DocPrefsDialog) -> Option<DocPrefsChoice>;
}

// -----------------------------------------------------------------------------
// Wire fields & Session state machine
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireField {
    pub id: String,
    pub code: String,
    pub text: String,
    #[serde(default, deserialize_with = "flexible_note_index")]
    pub note_index: Option<usize>,
    #[serde(default)]
    pub note_type: Option<i64>,
    #[serde(default)]
    pub adjacent: Option<Value>,
}

/// The Google Docs client sends `"noteIndex": ""` for a field that is not in a footnote.
fn flexible_note_index<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    Ok(value_as_flexible_usize(&Value::deserialize(d)?))
}

impl WireField {
    fn is_adjacent(&self) -> bool {
        match &self.adjacent {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => s == "true",
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    #[serde(rename = "documentID", default)]
    pub document_id: String,
    #[serde(default)]
    pub output_format: String,
    #[serde(default)]
    pub supported_notes: Vec<String>,
    #[serde(default)]
    pub supports_text_insertion: bool,
    #[serde(default)]
    pub supports_citation_merging: bool,
    #[serde(default)]
    pub processor_name: String,
}

#[derive(Debug, Clone)]
pub struct ParsedField {
    pub wire: WireField,
    pub index: usize,
    pub kind: FieldKind,
    pub cite: Option<CitationData>,
    pub bibl: Option<BibliographyData>,
    pub note_index: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Item,
    Bibl,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateMode {
    Normal,
    Refresh,
    Reset,
}

#[derive(Debug, Clone)]
pub struct IntegrationOptions {
    pub ui_poll_window_ms: i64,
    pub dialog_timeout_ms: i64,
    pub client_answer_timeout_ms: i64,
}

impl Default for IntegrationOptions {
    fn default() -> Self {
        Self {
            ui_poll_window_ms: 60_000,
            dialog_timeout_ms: 15 * 60_000,
            client_answer_timeout_ms: 10 * 60_000,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDialogInfo {
    pub id: String,
    pub kind: DialogKind,
    pub payload: Value,
    pub secret: String,
    #[serde(skip)]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct ClientCommand {
    pub command: String,
    pub arguments: Vec<Value>,
}

impl ClientCommand {
    fn to_json(&self) -> Value {
        json!({ "command": self.command, "arguments": self.arguments })
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
enum AfterAction {
    Finish,
    SaveAndFinish,
    DispatchAfterInit,
    AfterRemoveCodesConfirm,
    AfterSetDocPrefs,
    CiteAfterCanInsert { note: bool },
    CiteAfterInsert { note: bool },
    CiteAfterHandEditCheck { field: WireField, old: Option<CitationData>, is_new: bool, note: bool },
    CiteAfterCorruptFieldAlert,
    UpdateLoop,
    UpdateAfterHandEditAlert { active_idx: usize },
    BibAfterEditConfirm { old_field: Option<WireField> },
    BibAfterCheckCanInsert,
    BibAfterCursorInField,
    BibAfterReplaceAlert { at: WireField },
    BibAfterInsert,
    BibEditorAfterUpdate { bf_id: String },
    BibEditorAfterFields,
    WaitAlertThenFinish,
}

#[allow(dead_code)]
struct UpdateState {
    mode: UpdateMode,
    force_bibliography: bool,
    ignore_edits: bool,
    fields: Vec<ParsedField>,
    active_indices: Vec<usize>, // indices into `fields`
    live_bibl_indices: Vec<usize>,
    to_delete: BTreeSet<usize>,
    to_remove_code: BTreeSet<usize>,
    doc_citations: Vec<DocCitationInput>,
    formatted_citations: BTreeMap<String, Vec<Run>>,
    bibliography: Option<FormattedBibliography>,
    lib: Option<IntegrationLibrary>,
    // Reverse iteration cursors:
    item_rev_pos: usize,
    bibl_rev_pos: usize,
    remove_list: Vec<usize>,
    delete_list: Vec<usize>,
    stage: UpdateStage,
    pending_field_text: Option<String>,
    pending_props: Option<CitationProperties>,
    pending_code: Option<String>,
    pending_edited: bool,
    pending_set_text_only: bool,
    /// The fields' visible texts have been asked for and not yet answered (`codesOnly` clients).
    awaiting_texts: bool,
    /// The writes collected for one `Document.writeFields` (`batchWrite` clients).
    batch: Vec<Value>,
    /// Waiting for `Document.writeFields` to succeed before committing `pending_doc_copy`.
    awaiting_batch_write: bool,
    /// `Document.setBibliographyStyle` ran in this update (formatting changed -> rewrite whole list).
    bib_style_changed: bool,
    /// Bibliography copy to store in `IntegrationState::doc_copies` once writes succeed.
    pending_doc_copy: Option<(String, doc_copy::DocCopy)>,
    /// The bibliography being updated keeps its text: the user edited it and said so.
    keep_list: bool,
}

/// What a client of this server announced it can do beyond Zotero's commands. All off for Zotero's own plugins,
/// LibreOffice, WordCraft and Google Docs, which see no change.
#[derive(Debug, Clone, Copy, Default)]
struct Abilities {
    /// `Document.getFields` may be answered without the fields' visible text; the text of the few fields about to be
    /// written is then asked for with `Document.getFieldTexts`.
    codes_only: bool,
    /// The writes of an update come as one `Document.writeFields`.
    batch_write: bool,
}

/// What one citation field is to hold after an update.
struct ItemUpdate {
    code: String,
    /// The new text as `Field.setText` takes it, and whether that is rich; `None` while the text stays.
    text: Option<(String, bool)>,
    runs: Vec<Run>,
}

/// The data and text of the citation at `pos` of the active ones after the update. `edited`: its text differs from
/// what was last written and the user did not ask to keep it, so it is written even when the formatting is the same.
fn item_after_update(
    st: &mut UpdateState,
    db: &dyn SqlBackend,
    pos: usize,
    mut props: CitationProperties,
    edited: bool,
    output_format: &str,
    uri_base: &str,
) -> ItemUpdate {
    let f = &st.fields[st.active_indices[pos]];
    let dc = &st.doc_citations[pos];
    let orig_props = &f.cite.as_ref().unwrap().properties;
    let mut text = None;
    let mut written = Vec::new();

    if props.dont_update != Some(true) {
        let custom_runs = props
            .custom
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(rich_to_runs);
        let runs = custom_runs
            .as_deref()
            .or_else(|| st.formatted_citations.get(&dc.citation_id).map(Vec::as_slice));
        if let Some(r) = runs {
            let formatted = if output_format == "rtf" {
                runs_to_rtf(r)
            } else {
                runs_to_html(r)
            };
            if st.mode == UpdateMode::Reset
                || Some(formatted.as_str()) != props.formatted_citation.as_deref()
                || edited
            {
                let plain = runs_to_plain(r);
                let is_rich = runs_need_rich(r);
                text = Some(if output_format == "rtf" {
                    if is_rich {
                        (format!("{{\\rtf {formatted}}}"), true)
                    } else {
                        (plain.clone(), false)
                    }
                } else if is_rich || plain.contains(['<', '>', '&']) {
                    (formatted.clone(), true)
                } else {
                    (plain.clone(), false)
                });
                written = r.to_vec();
                props.formatted_citation = Some(formatted);
                props.plain_citation = Some(plain);
            }
        }
    }

    // In Normal mode (add/edit citation, Zotero's FORCE_CITATIONS_FALSE), leave untouched
    // citations alone instead of rewriting their embedded itemData from the library.
    if st.mode == UpdateMode::Normal
        && text.is_none()
        && !edited
        && props.note_index == Some(dc.note_index)
        && props.dont_update == orig_props.dont_update
    {
        let lib = st.lib.get_or_insert_with(|| IntegrationLibrary::new(db));
        let uri_needs_update = f.cite.as_ref().unwrap().citation_items.iter().any(|ci| {
            if let Ok(Some(r)) = lib.resolve(db, ci)
                && let Some(rkey) = &r.key
            {
                let local = item_uri(uri_base, rkey);
                !ci.uris.contains(&local) && !keys_of_citation_item(ci).contains(rkey)
            } else {
                false
            }
        });
        if !uri_needs_update {
            return ItemUpdate {
                code: f.wire.code.trim().to_owned(),
                text: None,
                runs: Vec::new(),
            };
        }
    }

    props.note_index = Some(dc.note_index);
    let mut data_out = f.cite.clone().unwrap();
    data_out.properties = props;
    let lib = st.lib.get_or_insert_with(|| IntegrationLibrary::new(db));
    for ci in &mut data_out.citation_items {
        if let Ok(Some(r)) = lib.resolve(db, ci)
            && let Some(rkey) = &r.key
        {
            let nid = if ci.id.is_number() {
                ci.id.clone()
            } else {
                Value::from(numeric_id(rkey))
            };
            ci.id = nid.clone();
            let mut item_csl = r.csl;
            item_csl.insert("id".into(), nid);
            ci.item_data = Some(item_csl);
            let local = item_uri(uri_base, rkey);
            if !ci.uris.contains(&local) && !keys_of_citation_item(ci).contains(rkey) {
                ci.uris.push(local);
            }
        }
    }
    if data_out.schema.is_none() {
        data_out.schema = Some(CITATION_SCHEMA.to_owned());
    }
    ItemUpdate {
        code: format_prefixed_json("ITEM CSL_CITATION ", &data_out, ""),
        text,
        runs: written,
    }
}

// ---- a reference list the user edited ------------------------------------------------------------
//
// The bibliography's field code keeps a fingerprint of the list as it was written (`zincText`). A list that no longer
// reads like it was edited by hand, and is asked about before it is replaced. Keys Zotero's plugin does not know are
// kept by nobody but Zinc: when a code lacks the fingerprint nothing is known, and the list is replaced as before.

const LIST_TEXT_KEY: &str = "zincText";
/// Set while the user keeps an edited list: it is left alone until a Refresh asks again.
const LIST_KEPT_KEY: &str = "zincKeep";
const LIST_QUESTION: &str = "The reference list was edited by hand. Do you want to keep your changes?\n\nIf you keep them, the list gets no new references until you Refresh.";

/// Length and hash (FNV-1a) of what a reference list says. White space, line and paragraph breaks and invisible
/// characters are left out, and every hyphen and dash counts alike: a word processor gives back other ones than were
/// written. `None` for a list that says nothing (also the `{Bibliography}` placeholder).
fn list_fingerprint(text: &str) -> Option<String> {
    let (mut count, mut hash) = (0u32, 0xcbf2_9ce4_8422_2325u64);
    let mut utf8 = [0u8; 4];
    for c in text.chars() {
        let c = match c {
            '\u{1e}' | '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{feff}' => continue,
            c if c.is_whitespace() || c.is_control() => continue,
            c => c,
        };
        count += 1;
        for b in c.encode_utf8(&mut utf8).bytes() {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    (count > 0 && text.trim() != "{Bibliography}").then(|| format!("{count}:{hash:016x}"))
}

/// The bibliography's runs, one paragraph per entry (as the sidebar writes them).
fn bibliography_runs(bib: &FormattedBibliography) -> Vec<Run> {
    let mut runs = Vec::new();
    for (n, entry) in bib.all.iter().filter(|e| !e.omitted).enumerate() {
        if n > 0 {
            runs.push(Run {
                t: "\r".to_owned(),
                ..Default::default()
            });
        }
        runs.extend_from_slice(&entry.runs);
    }
    runs
}

/// Non-omitted bibliography entries for [`doc_copy::DocCopy`] and single-range diffing.
fn bibliography_entries(bib: &FormattedBibliography) -> Vec<doc_copy::Entry> {
    bib.all
        .iter()
        .filter(|e| !e.omitted)
        .map(|e| doc_copy::Entry {
            key: e.ids.join(","),
            runs: e.runs.clone(),
        })
        .collect()
}

/// True when any entry contains an internal paragraph/line break (breaks 1-entry == 1-paragraph).
fn entries_have_line_break(entries: &[doc_copy::Entry]) -> bool {
    entries
        .iter()
        .any(|e| e.runs.iter().any(|r| r.t.contains(['\r', '\n'])))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateStage {
    ItemsCheckEdit,
    ItemsSelectWait,
    ItemsAlertWait,
    ItemsSetText,
    ItemsSetCode,
    BiblsCheckEdit,
    BiblsSelectWait,
    BiblsAlertWait,
    BiblsSetCode,
    BiblsSetStyle,
    BiblsSetText,
    RemoveCodes,
    Deletes,
    Done,
}

#[allow(dead_code)]
struct ActiveTransaction {
    command: String,
    opened: bool,
    info: AppInfo,
    prefs: DocPrefs,
    is_new: bool,
    uri_base: String,
    wait_kind: WaitKind,
    queue: Vec<(ClientCommand, AfterAction)>,
    pending_after: AfterAction,
    // Context across steps:
    old_prefs_for_set: Option<DocPrefs>,
    have_fields_for_set: bool,
    prefetched_fields: Option<Vec<WireField>>,
    cite_field: Option<WireField>,
    cite_old: Option<CitationData>,
    cite_is_new: bool,
    cite_note: bool,
    update_state: Option<UpdateState>,
    update_return: UpdateReturnTarget,
    last_command_sent_ms: i64,
    abandoned: bool,
    completed: bool,
    last_client_response: Option<ClientCommand>,
    client: Abilities,
    /// The citation the client picked itself (`addCitation`): used instead of opening the citation dialog.
    picked: Option<CitationChoice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitKind {
    Client,
    Dialog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateReturnTarget {
    SaveAndFinish,
    BibEditor { bf_id_idx: usize },
}

/// Which fields need their visible text (`Field_getText`) read when a transport adapter
/// (such as Port 23116) translates a `Document.getFields` reply that omits inline text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GetFieldsTextMode {
    /// Visible field text is unused by the current step.
    None,
    /// Only bibliography (`BIBL`) fields need their visible text (e.g. `setDocPrefs` Reset).
    BibliographyOnly,
    /// Bibliography fields and editable (`dontUpdate != true`) citation fields need text.
    AllEditable,
}

#[derive(Debug)]
pub enum StepOutput {
    ClientCommand(ClientCommand),
    WaitingForDialog(PendingDialogInfo),
    Completed,
}

pub struct IntegrationState {
    pub options: IntegrationOptions,
    pub last_poll_ms: i64,
    /// The host can open a window for a dialog, so dialogs are queued even when none polls yet.
    pub opens_dialog_window: bool,
    pub pending_dialog: Option<PendingDialogInfo>,
    tx: Option<ActiveTransaction>,
    // Holds `bf.wire.id` during bibliography editor flow
    bib_editor_field_id: String,
    // Ids of the works the document cites, kept while the bibliography editor is open
    bib_editor_cited: BTreeSet<String>,
    /// Last-written bibliography copy per document for single-range updates (`doc_copy`).
    doc_copies: doc_copy::DocCopies,
}

impl Default for IntegrationState {
    fn default() -> Self {
        Self::new()
    }
}

impl IntegrationState {
    pub fn new() -> Self {
        Self {
            options: IntegrationOptions::default(),
            last_poll_ms: -1_000_000_000,
            opens_dialog_window: false,
            pending_dialog: None,
            tx: None,
            bib_editor_field_id: String::new(),
            bib_editor_cited: BTreeSet::new(),
            doc_copies: doc_copy::DocCopies::new(),
        }
    }

    /// Record a document's formatted bibliography copy (e.g. from background prepare).
    /// Safe if the document changes later: `doc_copy::matches_text` checks the exact text before any range edit.
    pub fn seed_doc_copy(
        &mut self,
        doc_id: &str,
        style_id: &str,
        locale: &str,
        bib: &FormattedBibliography,
    ) {
        if doc_id.is_empty() {
            return;
        }
        self.doc_copies.insert(
            doc_id.to_owned(),
            doc_copy::DocCopy {
                entries: bibliography_entries(bib),
                style_id: style_id.to_owned(),
                locale: locale.to_owned(),
            },
        );
    }

    pub fn in_progress(&self) -> bool {
        self.tx.is_some()
    }

    pub fn ui_available(&self, has_custom_ui: bool, now_ms: i64) -> bool {
        has_custom_ui
            || self.opens_dialog_window
            || (self.last_poll_ms >= 0
                && now_ms - self.last_poll_ms < self.options.ui_poll_window_ms)
    }

    /// Expire timed-out pending dialogs or client answers.
    pub fn tick_timeouts(&mut self, now_ms: i64) {
        if let Some(ref dlg) = self.pending_dialog
            && now_ms - dlg.created_at_ms > self.options.dialog_timeout_ms
        {
            // Nobody answered: the command ends, or the next command would be refused with 503 for good.
            self.pending_dialog = None;
            self.tx = None;
        }
        if let Some(ref tx) = self.tx
            && tx.wait_kind == WaitKind::Client
            && now_ms - tx.last_command_sent_ms > self.options.client_answer_timeout_ms
        {
            self.tx = None;
            self.pending_dialog = None;
        }
    }

    pub fn exec_command(
        &mut self,
        command: &str,
        now_ms: i64,
    ) -> Result<ClientCommand, (u16, String)> {
        self.tick_timeouts(now_ms);
        if self.tx.is_some() {
            return Err((
                503,
                "Integration transaction is already in progress".to_owned(),
            ));
        }
        let lib_uri = "http://zotero.org/users/local/znlocal0".to_owned();
        let cmd = ClientCommand {
            command: "Application.getActiveDocument".to_owned(),
            arguments: Vec::new(),
        };
        let tx = ActiveTransaction {
            command: command.to_owned(),
            opened: false,
            info: AppInfo::default(),
            prefs: default_prefs("vancouver", ""),
            is_new: true,
            uri_base: lib_uri,
            wait_kind: WaitKind::Client,
            queue: Vec::new(),
            pending_after: AfterAction::Finish, // handled specially on !opened
            old_prefs_for_set: None,
            have_fields_for_set: false,
            prefetched_fields: None,
            cite_field: None,
            cite_old: None,
            cite_is_new: false,
            cite_note: false,
            update_state: None,
            update_return: UpdateReturnTarget::SaveAndFinish,
            last_command_sent_ms: now_ms,
            abandoned: false,
            completed: false,
            last_client_response: None,
            client: Abilities::default(),
            picked: None,
        };
        self.tx = Some(tx);
        Ok(cmd)
    }

    /// For a client that announced abilities with its `execCommand`: note them and the citation it picked, and answer
    /// with the ones this server honours (the first command's argument, so the client can tell an older Zinc, which
    /// sends none, from this one).
    pub fn extend_command(&mut self, abilities: &Value, picked: Option<CitationChoice>) -> Value {
        let Some(tx) = self.tx.as_mut() else {
            return Value::Null;
        };
        let announced = |name: &str| {
            abilities
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(name)))
        };
        tx.client = Abilities {
            codes_only: announced("codesOnly"),
            batch_write: announced("batchWrite"),
        };
        if tx.command == "addCitation" && announced("pickedItem") {
            tx.picked = picked;
        }
        let mut honoured = Vec::new();
        for (on, name) in [
            (tx.client.codes_only, "codesOnly"),
            (tx.client.batch_write, "batchWrite"),
            (tx.picked.is_some(), "pickedItem"),
        ] {
            if on {
                honoured.push(Value::from(name));
            }
        }
        json!({ "zincAbilities": honoured })
    }

    pub fn poll_dialogs(&mut self, now_ms: i64) -> Value {
        self.tick_timeouts(now_ms);
        self.last_poll_ms = now_ms;
        let list: Vec<Value> = self
            .pending_dialog
            .iter()
            .map(|d| {
                json!({
                    "id": d.id,
                    "kind": d.kind,
                    "payload": d.payload,
                    "secret": d.secret,
                })
            })
            .collect();
        json!({
            "pending": list,
            "inProgress": self.tx.is_some(),
        })
    }

    /// Hint for transport adapters (such as the Port 23116 socket server) indicating which
    /// fields need their visible text (`Field_getText`) read for the currently pending
    /// `Document.getFields` command.
    pub fn get_fields_text_mode(&self) -> GetFieldsTextMode {
        let Some(tx) = self.tx.as_ref() else {
            return GetFieldsTextMode::AllEditable;
        };
        if let Some(ref st) = tx.update_state {
            return match st.mode {
                UpdateMode::Reset => GetFieldsTextMode::BibliographyOnly,
                UpdateMode::Refresh | UpdateMode::Normal => GetFieldsTextMode::AllEditable,
            };
        }
        match tx.pending_after {
            AfterAction::AfterSetDocPrefs => {
                // `refresh` reuses the `requires_fields` response directly inside `start_update`,
                // so fetch editable field texts once up front.
                if tx.command == "refresh" {
                    GetFieldsTextMode::AllEditable
                } else {
                    GetFieldsTextMode::None
                }
            }
            AfterAction::BibAfterInsert
            | AfterAction::AfterRemoveCodesConfirm
            | AfterAction::BibAfterEditConfirm { .. }
            | AfterAction::BibEditorAfterFields => GetFieldsTextMode::None,
            _ => GetFieldsTextMode::AllEditable,
        }
    }

    pub fn answer_dialog(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        id: &str,
        secret: &str,
        result: Option<Value>,
        now_ms: i64,
    ) -> Result<Option<ClientCommand>, (u16, Value)> {
        self.last_poll_ms = now_ms;
        let Some(ref dlg) = self.pending_dialog else {
            return Err((404, json!({ "error": "no such dialog" })));
        };
        if dlg.id != id {
            return Err((404, json!({ "error": "no such dialog" })));
        }
        if secret != dlg.secret {
            return Err((403, json!({ "error": "missing or wrong dialog secret" })));
        }
        let kind = dlg.kind;
        self.pending_dialog = None;
        let out = self.resume_after_dialog(db, fmt, kind, result, now_ms);
        Ok(out)
    }

    /// No window came to show the open dialog: tell the user in the document and end the command.
    /// Returns the next command for the word processor, or `None` when no dialog is open.
    pub fn dialog_not_shown(&mut self, now_ms: i64) -> Option<ClientCommand> {
        let kind = self.pending_dialog.take()?.kind;
        self.tx.as_mut()?.wait_kind = WaitKind::Client;
        let step = match kind {
            DialogKind::Citation => self.citation_dialog_missing(now_ms),
            DialogKind::Bibliography => self.bibliography_editor_missing(now_ms),
            DialogKind::DocPrefs => self.trigger_alert_or_finish(
                "Zinc is not showing its document preferences. Open Zinc and try again.".to_owned(),
                now_ms,
            ),
        };
        match step {
            StepOutput::ClientCommand(cmd) => Some(cmd),
            StepOutput::WaitingForDialog(_) | StepOutput::Completed => None,
        }
    }

    pub fn respond(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        data: Value,
        now_ms: i64,
    ) -> Result<StepOutput, (u16, String)> {
        self.tick_timeouts(now_ms);
        if self.tx.is_none() {
            return Err((
                409,
                "No integration transaction is in progress".to_owned(),
            ));
        }

        // Handle client error payload
        if let Some(obj) = data.as_object()
            && let Some(err_kind) = obj.get("error").and_then(Value::as_str)
            && !err_kind.is_empty()
        {
            if let Some(ref tx) = self.tx
                && !tx.info.document_id.is_empty()
            {
                // A failed or aborted write leaves the document's bibliography state uncertain: drop cached copy.
                self.doc_copies.remove(&tx.info.document_id);
            }
            let msg = obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let display = if err_kind == "Alert" {
                msg
            } else {
                format!("Zinc could not complete the command. {err_kind}: {msg}")
            };
            return Ok(self.trigger_alert_or_finish(display, now_ms));
        }

        let opened = self.tx.as_ref().unwrap().opened;
        if !opened {
            // Response to Application.getActiveDocument
            let lib = IntegrationLibrary::new(db);
            let tx = self.tx.as_mut().unwrap();
            tx.uri_base = lib.uri_base;
            tx.opened = true;
            tx.info = AppInfo {
                document_id: data
                    .get("documentID")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                output_format: data
                    .get("outputFormat")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("html")
                    .to_owned(),
                supported_notes: data
                    .get("supportedNotes")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_else(|| vec!["footnotes".to_owned()]),
                supports_text_insertion: data
                    .get("supportsTextInsertion")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                supports_citation_merging: data
                    .get("supportsCitationMerging")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                processor_name: data
                    .get("processorName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("HTTP Integration")
                    .to_owned(),
            };
            let doc_id = tx.info.document_id.clone();
            tx.pending_after = AfterAction::DispatchAfterInit;
            // First ask Document.getDocumentData
            let cmd = ClientCommand {
                command: "Document.getDocumentData".to_owned(),
                arguments: vec![Value::String(doc_id)],
            };
            tx.last_command_sent_ms = now_ms;
            return Ok(StepOutput::ClientCommand(cmd));
        }

        // Check if we are in `DispatchAfterInit` waiting for getDocumentData vs getFields(require) vs init(docPrefs)
        let action = self.tx.as_ref().unwrap().pending_after.clone();
        match action {
            AfterAction::DispatchAfterInit => {
                // We just received Document.getDocumentData
                let raw = data.as_str().unwrap_or("");
                if raw == "ZOTERO_TRANSFER_DOCUMENT" {
                    return Ok(self.trigger_alert_or_finish(
                        "This document was exported for transfer between word processors. Importing it is not supported by Zinc.".to_owned(),
                        now_ms,
                    ));
                }
                let parsed = parse_prefs_xml(Some(raw));
                let tx = self.tx.as_mut().unwrap();
                tx.is_new = parsed.as_ref().is_none_or(|p| p.field_type.is_empty());
                if let Some(p) = parsed {
                    tx.prefs = p;
                } else {
                    tx.prefs = default_prefs("vancouver", "");
                    tx.prefs.field_type.clear();
                }

                let command = tx.command.clone();
                if matches!(
                    command.as_str(),
                    "editCitation"
                        | "addBibliography"
                        | "editBibliography"
                        | "addEditBibliography"
                        | "refresh"
                        | "removeCodes"
                ) {
                    let ft = if tx.prefs.field_type.is_empty() {
                        "Field".to_owned()
                    } else {
                        tx.prefs.field_type.clone()
                    };
                    let doc_id = tx.info.document_id.clone();
                    tx.pending_after = AfterAction::WaitAlertThenFinish; // temp tag overridden below
                    // Actually let's use queue or specific AfterAction!
                    tx.pending_after = AfterAction::BibAfterEditConfirm { old_field: None }; // nope, let's be explicit!
                    let _ = ft;
                    let _ = doc_id;
                }
                return Ok(self.start_command_after_load(db, fmt, ui, now_ms));
            }
            _ => {}
        }

        // Handle queued commands / specific states cleanly
        Ok(self.step_with_client_answer(db, fmt, ui, data, now_ms))
    }

    fn start_command_after_load(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        now_ms: i64,
    ) -> StepOutput {
        let tx = self.tx.as_ref().unwrap();
        let command = tx.command.clone();
        let doc_id = tx.info.document_id.clone();

        if command == "setDocPrefs" {
            return self.ask_doc_prefs_dialog(db, fmt, ui, now_ms);
        }

        if !matches!(
            command.as_str(),
            "addCitation"
                | "editCitation"
                | "addEditCitation"
                | "addNote"
                | "addBibliography"
                | "editBibliography"
                | "addEditBibliography"
                | "refresh"
                | "removeCodes"
        ) {
            return self.trigger_alert_or_finish(
                format!("The command \"{command}\" is not supported by Zinc."),
                now_ms,
            );
        }

        let requires_fields = matches!(
            command.as_str(),
            "editCitation"
                | "addBibliography"
                | "editBibliography"
                | "addEditBibliography"
                | "refresh"
                | "removeCodes"
        );
        if requires_fields {
            let ft = if tx.prefs.field_type.is_empty() {
                "Field".to_owned()
            } else {
                tx.prefs.field_type.clone()
            };
            let tx_m = self.tx.as_mut().unwrap();
            tx_m.pending_after = AfterAction::BibAfterCheckCanInsert; // reused marker: see below
            // Let's use explicit queue / `have_fields_for_set`!
            tx_m.have_fields_for_set = true; // marks: checking require-fields before init
            tx_m.pending_after = AfterAction::AfterSetDocPrefs;
            tx_m.last_command_sent_ms = now_ms;
            return StepOutput::ClientCommand(ClientCommand {
                command: "Document.getFields".to_owned(),
                arguments: vec![Value::String(doc_id), Value::String(ft)],
            });
        }

        self.after_require_check(db, fmt, ui, now_ms)
    }

    fn after_require_check(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        now_ms: i64,
    ) -> StepOutput {
        let needs_init = self.tx.as_ref().unwrap().prefs.field_type.is_empty();
        if needs_init {
            return self.ask_doc_prefs_dialog(db, fmt, ui, now_ms);
        }
        self.begin_dispatched_command(db, fmt, ui, now_ms)
    }

    fn ask_doc_prefs_dialog(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        now_ms: i64,
    ) -> StepOutput {
        // Clear any prefetched fields before showing an interactive dialog so the document is
        // re-read fresh if the user takes time in the dialog.
        self.tx.as_mut().unwrap().prefetched_fields = None;
        let tx = self.tx.as_ref().unwrap();
        let (qc_style, qc_locale) = fmt.quick_copy_settings(db);
        let cur_style = style_url_to_id(&tx.prefs.style_id);
        let req = DocPrefsDialog {
            style: if cur_style.is_empty() {
                qc_style.clone()
            } else {
                cur_style
            },
            locale: tx.prefs.locale.clone(),
            note_type: tx.prefs.note_type,
            field_type: if tx.prefs.field_type.is_empty() {
                "Field".to_owned()
            } else {
                tx.prefs.field_type.clone()
            },
            supported_notes: tx.info.supported_notes.clone(),
            delay_citation_updates: tx.prefs.delay_citation_updates,
            automatic_journal_abbreviations: tx.prefs.automatic_journal_abbreviations,
            is_new: tx.is_new,
        };
        if let Some(u) = ui {
            let choice = u.doc_prefs(&req);
            return self.apply_doc_prefs_choice(db, fmt, Some(u), choice, now_ms);
        }
        if self.ui_available(false, now_ms) {
            let dlg = PendingDialogInfo {
                id: new_citation_id(),
                kind: DialogKind::DocPrefs,
                payload: serde_json::to_value(&req).unwrap_or(Value::Null),
                secret: random_id(24),
                created_at_ms: now_ms,
            };
            self.pending_dialog = Some(dlg.clone());
            self.tx.as_mut().unwrap().wait_kind = WaitKind::Dialog;
            return StepOutput::WaitingForDialog(dlg);
        }
        let fallback = if tx.is_new {
            Some(DocPrefsChoice {
                style: qc_style,
                locale: Some(qc_locale),
                note_type: Some(1),
                field_type: Some("Field".to_owned()),
                ..Default::default()
            })
        } else {
            None
        };
        self.apply_doc_prefs_choice(db, fmt, None, fallback, now_ms)
    }

    fn apply_doc_prefs_choice(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        choice: Option<DocPrefsChoice>,
        now_ms: i64,
    ) -> StepOutput {
        let Some(ch) = choice.filter(|c| !c.style.is_empty()) else {
            // UserCancelled: still saves prefs if field_type is set!
            return self.save_and_finish(now_ms);
        };
        let style_id = ch
            .style
            .strip_prefix("https://www.zotero.org/styles/")
            .or_else(|| ch.style.strip_prefix("http://www.zotero.org/styles/"))
            .unwrap_or(&ch.style)
            .to_owned();
        let resolved = match fmt.resolve_style(&style_id) {
            Ok(r) => r,
            Err(_) => {
                return self.trigger_alert_or_finish(
                    format!("The citation style \"{style_id}\" could not be loaded."),
                    now_ms,
                );
            }
        };
        let tx = self.tx.as_mut().unwrap();
        let old = if tx.is_new {
            None
        } else {
            Some(tx.prefs.clone())
        };
        tx.old_prefs_for_set = old.clone();
        tx.prefs.style_id = style_id_to_url(&style_id);
        tx.prefs.locale = ch.locale.unwrap_or_default();
        if let Some(ft) = ch.field_type.filter(|s| !s.is_empty()) {
            tx.prefs.field_type = ft;
        } else if tx.prefs.field_type.is_empty() {
            tx.prefs.field_type = "Field".to_owned();
        }
        tx.prefs.note_type = if resolved.xclass == "note" {
            if ch.note_type == Some(2) { 2 } else { 1 }
        } else {
            0
        };
        if let Some(d) = ch.delay_citation_updates {
            tx.prefs.delay_citation_updates = d;
        }
        if let Some(a) = ch.automatic_journal_abbreviations {
            tx.prefs.automatic_journal_abbreviations = a;
        }
        tx.prefs.has_bibliography = resolved.has_bibliography;
        tx.prefs.bibliography_style_has_been_set = false;
        tx.is_new = false;

        if tx.command == "setDocPrefs" {
            if let Some(old_p) = old {
                let convert = old_p.note_type != tx.prefs.note_type
                    || old_p.field_type != tx.prefs.field_type;
                if convert {
                    let old_ft = if old_p.field_type.is_empty() {
                        "Field".to_owned()
                    } else {
                        old_p.field_type.clone()
                    };
                    let doc_id = tx.info.document_id.clone();
                    tx.pending_after = AfterAction::BibAfterInsert; // marker for setDocPrefs readFields
                    tx.last_command_sent_ms = now_ms;
                    return StepOutput::ClientCommand(ClientCommand {
                        command: "Document.getFields".to_owned(),
                        arguments: vec![Value::String(doc_id), Value::String(old_ft)],
                    });
                }
                return self.start_update(
                    db,
                    fmt,
                    UpdateMode::Reset,
                    true,
                    true,
                    UpdateReturnTarget::SaveAndFinish,
                    now_ms,
                );
            }
            return self.save_and_finish(now_ms);
        }

        self.begin_dispatched_command(db, fmt, ui, now_ms)
    }

    fn begin_dispatched_command(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        now_ms: i64,
    ) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        let command = tx.command.clone();
        let doc_id = tx.info.document_id.clone();
        let ft = if tx.prefs.field_type.is_empty() {
            "Field".to_owned()
        } else {
            tx.prefs.field_type.clone()
        };
        let _ = db;

        match command.as_str() {
            "addCitation" => {
                tx.pending_after = AfterAction::CiteAfterCanInsert { note: false };
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Document.canInsertField".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::String(ft)],
                })
            }
            "addNote" => {
                tx.pending_after = AfterAction::CiteAfterCanInsert { note: true };
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Document.canInsertField".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::String(ft)],
                })
            }
            "editCitation" | "addEditCitation" => {
                tx.pending_after = AfterAction::CiteAfterHandEditCheck {
                    field: WireField {
                        id: String::new(),
                        code: String::new(),
                        text: String::new(),
                        note_index: None,
                        note_type: None,
                        adjacent: None,
                    },
                    old: None,
                    is_new: false,
                    note: false,
                };
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Document.cursorInField".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::String(ft)],
                })
            }
            "addBibliography" | "editBibliography" | "addEditBibliography" => {
                let style_id = style_url_to_id(&tx.prefs.style_id);
                let prefetched = tx.prefetched_fields.take();
                match fmt.resolve_style(&style_id) {
                    Ok(s) if !s.has_bibliography => self.trigger_alert_or_finish(
                        "The selected citation style does not define a bibliography.".to_owned(),
                        now_ms,
                    ),
                    Err(e) => self.trigger_alert_or_finish(
                        format!("Zinc could not complete the command. {e}"),
                        now_ms,
                    ),
                    Ok(_) => {
                        if let Some(wires) = prefetched {
                            return self.handle_bib_after_fields(db, fmt, wires, now_ms);
                        }
                        let tx_m = self.tx.as_mut().unwrap();
                        tx_m.pending_after = AfterAction::BibAfterEditConfirm { old_field: None };
                        tx_m.last_command_sent_ms = now_ms;
                        StepOutput::ClientCommand(ClientCommand {
                            command: "Document.getFields".to_owned(),
                            arguments: vec![Value::String(doc_id), Value::String(ft)],
                        })
                    }
                }
            }
            "refresh" => {
                if let Some(wires) = tx.prefetched_fields.take() {
                    return self.start_update_with_wires(
                        db,
                        fmt,
                        ui,
                        UpdateMode::Refresh,
                        true,
                        false,
                        UpdateReturnTarget::SaveAndFinish,
                        wires,
                        now_ms,
                    );
                }
                self.start_update(
                    db,
                    fmt,
                    UpdateMode::Refresh,
                    true,
                    false,
                    UpdateReturnTarget::SaveAndFinish,
                    now_ms,
                )
            }
            "removeCodes" => {
                if let Some(wires) = tx.prefetched_fields.take() {
                    return self.queue_remove_codes_and_confirm(wires, now_ms);
                }
                tx.pending_after = AfterAction::AfterRemoveCodesConfirm;
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Document.getFields".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::String(ft)],
                })
            }
            _ => {
                let _ = ui;
                self.trigger_alert_or_finish(
                    format!("The command \"{command}\" is not supported by Zinc."),
                    now_ms,
                )
            }
        }
    }

    fn step_with_client_answer(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        mut ui: Option<&mut dyn IntegrationUi>,
        data: Value,
        now_ms: i64,
    ) -> StepOutput {
        // First check if update_state is driving commands
        let in_update = self.tx.as_ref().is_some_and(|t| t.update_state.is_some());
        if in_update {
            return self.step_update(db, fmt, ui, data, now_ms);
        }

        let action = self.tx.as_ref().unwrap().pending_after.clone();
        match action {
            AfterAction::AfterSetDocPrefs => {
                let fields: Vec<WireField> = serde_json::from_value(data).unwrap_or_default();
                let tx = self.tx.as_mut().unwrap();
                if tx.have_fields_for_set && tx.command != "setDocPrefs" {
                    tx.have_fields_for_set = false;
                    if fields.is_empty() {
                        return self.trigger_alert_or_finish(
                            "To use this command, you must first insert a citation or bibliography.".to_owned(),
                            now_ms,
                        );
                    }
                    tx.prefetched_fields = Some(fields);
                    return self.after_require_check(db, fmt, ui, now_ms);
                }
                tx.have_fields_for_set = !fields.is_empty();
                self.ask_doc_prefs_dialog(db, fmt, ui, now_ms)
            }
            AfterAction::BibAfterInsert => {
                // `setDocPrefs` just got fields using old.field_type for `Document.convert`.
                let wires: Vec<WireField> = serde_json::from_value(data).unwrap_or_default();
                let parsed = parse_wire_fields(wires);
                if parsed.is_empty() {
                    self.tx.as_mut().unwrap().old_prefs_for_set = None;
                    return self.save_and_finish(now_ms);
                }
                let tx = self.tx.as_mut().unwrap();
                let old = tx.old_prefs_for_set.take().unwrap();
                let convert = old.note_type != tx.prefs.note_type
                    || old.field_type != tx.prefs.field_type;
                if convert {
                    let mut ids = Vec::with_capacity(parsed.len());
                    let mut types = Vec::with_capacity(parsed.len());
                    for f in &parsed {
                        if f.kind == FieldKind::Item
                            && f.cite
                                .as_ref()
                                .is_some_and(|c| c.properties.dont_update != Some(true))
                        {
                            ids.push(Value::String(f.wire.id.clone()));
                            types.push(Value::from(tx.prefs.note_type));
                        } else if f.kind == FieldKind::Bibl && old.field_type != tx.prefs.field_type
                        {
                            ids.push(Value::String(f.wire.id.clone()));
                            types.push(Value::from(0));
                        }
                    }
                    if !ids.is_empty() {
                        let doc_id = tx.info.document_id.clone();
                        let new_ft = tx.prefs.field_type.clone();
                        tx.pending_after = AfterAction::UpdateLoop;
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Document.convert".to_owned(),
                            arguments: vec![
                                Value::String(doc_id),
                                Value::Array(ids),
                                Value::String(new_ft),
                                Value::Array(types),
                            ],
                        });
                    }
                }
                self.start_update(
                    db,
                    fmt,
                    UpdateMode::Reset,
                    true,
                    true,
                    UpdateReturnTarget::SaveAndFinish,
                    now_ms,
                )
            }
            AfterAction::UpdateLoop => {
                // After a citation was written the document updates normally. After Document.convert
                // (setDocPrefs) the whole document is formatted again from scratch.
                let after_cite = matches!(
                    self.tx.as_ref().unwrap().command.as_str(),
                    "addCitation" | "editCitation" | "addEditCitation"
                );
                if after_cite {
                    // asks before it replaces text the user typed into another citation, as Zotero does (the citation
                    // just written has no stored plain text yet, so it is never asked about)
                    self.start_update(
                        db,
                        fmt,
                        UpdateMode::Normal,
                        false,
                        false,
                        UpdateReturnTarget::SaveAndFinish,
                        now_ms,
                    )
                } else {
                    self.start_update(
                        db,
                        fmt,
                        UpdateMode::Reset,
                        true,
                        true,
                        UpdateReturnTarget::SaveAndFinish,
                        now_ms,
                    )
                }
            }
            AfterAction::AfterRemoveCodesConfirm => {
                let tx = self.tx.as_mut().unwrap();
                if tx.queue.is_empty() && data.is_array() {
                    let wires: Vec<WireField> = serde_json::from_value(data).unwrap_or_default();
                    return self.queue_remove_codes_and_confirm(wires, now_ms);
                }
                // Response to displayAlert
                let ok = truthy_number(&data);
                if !ok {
                    self.tx.as_mut().unwrap().queue.clear();
                    return self.save_and_finish(now_ms);
                }
                self.drain_queue_or_save(now_ms)
            }
            AfterAction::Finish => {
                if !self.tx.as_ref().unwrap().queue.is_empty() {
                    return self.drain_queue_or_save(now_ms);
                }
                self.finish_cleanup_step(now_ms)
            }
            AfterAction::SaveAndFinish => self.save_and_finish(now_ms),
            AfterAction::WaitAlertThenFinish => self.finish_cleanup_step(now_ms),
            AfterAction::CiteAfterCanInsert { note } => {
                let can = data.as_bool().unwrap_or(false);
                if !can {
                    return self.trigger_alert_or_finish(
                        "Citations cannot be inserted at the current cursor position.".to_owned(),
                        now_ms,
                    );
                }
                let tx = self.tx.as_mut().unwrap();
                let style_id = style_url_to_id(&tx.prefs.style_id);
                let note_type = if note {
                    0
                } else {
                    match fmt.resolve_style(&style_id) {
                        Ok(s) if s.xclass == "note" => {
                            if tx.prefs.note_type != 0 {
                                tx.prefs.note_type
                            } else {
                                1
                            }
                        }
                        _ => 0,
                    }
                };
                let doc_id = tx.info.document_id.clone();
                let ft = tx.prefs.field_type.clone();
                tx.pending_after = AfterAction::CiteAfterInsert { note };
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Document.insertField".to_owned(),
                    arguments: vec![
                        Value::String(doc_id),
                        Value::String(ft),
                        Value::from(note_type),
                    ],
                })
            }
            AfterAction::CiteAfterInsert { note } => {
                let field: WireField = match serde_json::from_value(data) {
                    Ok(f) => f,
                    Err(e) => {
                        return self.trigger_alert_or_finish(
                            format!("Zinc could not complete the command. {e}"),
                            now_ms,
                        );
                    }
                };
                let tx = self.tx.as_mut().unwrap();
                let doc_id = tx.info.document_id.clone();
                let fid = field.id.clone();
                tx.pending_after = AfterAction::CiteAfterHandEditCheck {
                    field,
                    old: None,
                    is_new: true,
                    note,
                };
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Field.setCode".to_owned(),
                    arguments: vec![
                        Value::String(doc_id),
                        Value::String(fid),
                        Value::String("TEMP".to_owned()),
                    ],
                })
            }
            AfterAction::CiteAfterHandEditCheck {
                field,
                old,
                is_new,
                note,
            } => {
                let tx = self.tx.as_ref().unwrap();
                if field.id.is_empty() {
                    // Response to `Document.cursorInField`
                    if data.is_null() {
                        if tx.command == "editCitation" {
                            return self.trigger_alert_or_finish(
                                "Click on a citation to edit it.".to_owned(),
                                now_ms,
                            );
                        }
                        let doc_id = tx.info.document_id.clone();
                        let ft = tx.prefs.field_type.clone();
                        let tx_m = self.tx.as_mut().unwrap();
                        tx_m.pending_after = AfterAction::CiteAfterCanInsert { note: false };
                        tx_m.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Document.canInsertField".to_owned(),
                            arguments: vec![Value::String(doc_id), Value::String(ft)],
                        });
                    }
                    let wf: WireField = match serde_json::from_value(data) {
                        Ok(f) => f,
                        Err(e) => {
                            return self.trigger_alert_or_finish(
                                format!("Zinc could not complete the command. {e}"),
                                now_ms,
                            );
                        }
                    };
                    let parsed = parse_wire_field_code(&wf.code);
                    match parsed {
                        Some(ParsedFieldCode::Bibl(_)) => {
                            return self.trigger_alert_or_finish(
                                "The cursor is in a bibliography. Use Add/Edit Bibliography instead.".to_owned(),
                                now_ms,
                            );
                        }
                        Some(ParsedFieldCode::Item(c)) => {
                            if c.properties.dont_update == Some(true)
                                || is_hand_edited(&c.properties, &wf.text)
                            {
                                let msg = format!(
                                    "The citation was edited since Zotero created it. Editing it will discard those changes.\n\nOriginal: {}\nModified: {}",
                                    c.properties.plain_citation.as_deref().unwrap_or(""),
                                    wf.text
                                );
                                let doc_id = tx.info.document_id.clone();
                                let tx_m = self.tx.as_mut().unwrap();
                                tx_m.cite_field = Some(wf);
                                tx_m.cite_old = Some(c);
                                tx_m.cite_is_new = false;
                                tx_m.cite_note = false;
                                tx_m.pending_after = AfterAction::UpdateAfterHandEditAlert {
                                    active_idx: usize::MAX, // sentinel: cite hand-edit confirm
                                };
                                tx_m.last_command_sent_ms = now_ms;
                                return StepOutput::ClientCommand(ClientCommand {
                                    command: "Document.displayAlert".to_owned(),
                                    arguments: vec![
                                        Value::String(doc_id),
                                        Value::String(msg),
                                        Value::from(ICON_WARNING),
                                        Value::from(BTN_OK_CANCEL),
                                    ],
                                });
                            }
                            return self.open_citation_dialog(db, fmt, ui, wf, Some(c), false, false, now_ms);
                        }
                        None => {
                            // Mirror upstream Zotero (`Field.loadExisting` + `CitationField.resolveCorrupt`):
                            // - A `BIBL` field alerts that the cursor is in a bibliography.
                            // - An existing `ITEM`/`CITATION` field whose JSON is corrupt asks the
                            //   user before replacing it and never deletes it on Cancel.
                            // - Any other field (e.g. leftover `TEMP` placeholder from an aborted
                            //   command) opens a fresh citation dialog with `is_new = true`.
                            match classify_wire_field_kind(&wf.code) {
                                Some(RawFieldKind::Bibl) => {
                                    return self.trigger_alert_or_finish(
                                        "The cursor is in a bibliography. Use Add/Edit Bibliography instead.".to_owned(),
                                        now_ms,
                                    );
                                }
                                Some(RawFieldKind::Item) => {
                                    let doc_id = tx.info.document_id.clone();
                                    let tx_m = self.tx.as_mut().unwrap();
                                    tx_m.cite_field = Some(wf);
                                    tx_m.cite_old = None;
                                    tx_m.cite_is_new = false;
                                    tx_m.cite_note = false;
                                    tx_m.pending_after = AfterAction::CiteAfterCorruptFieldAlert;
                                    tx_m.last_command_sent_ms = now_ms;
                                    return StepOutput::ClientCommand(ClientCommand {
                                        command: "Document.displayAlert".to_owned(),
                                        arguments: vec![
                                            Value::String(doc_id),
                                            Value::String(
                                                "This citation field is corrupted and cannot be read. Do you want to replace it with a new citation?".to_owned(),
                                            ),
                                            Value::from(ICON_CAUTION),
                                            Value::from(BTN_OK_CANCEL),
                                        ],
                                    });
                                }
                                None => {
                                    return self.open_citation_dialog(db, fmt, ui, wf, None, true, false, now_ms);
                                }
                            }
                        }
                    }
                }
                // Response to `Field.setCode(TEMP)`
                self.open_citation_dialog(db, fmt, ui, field, old, is_new, note, now_ms)
            }
            AfterAction::CiteAfterCorruptFieldAlert => {
                if !truthy_number(&data) {
                    return self.save_and_finish(now_ms);
                }
                let tx = self.tx.as_mut().unwrap();
                let wf = tx.cite_field.clone().unwrap();
                self.open_citation_dialog(db, fmt, ui, wf, None, false, false, now_ms)
            }
            AfterAction::UpdateAfterHandEditAlert { active_idx: usize::MAX } => {
                if !truthy_number(&data) {
                    return self.save_and_finish(now_ms);
                }
                let tx = self.tx.as_mut().unwrap();
                let wf = tx.cite_field.clone().unwrap();
                let old = tx.cite_old.clone();
                let is_new = tx.cite_is_new;
                let note = tx.cite_note;
                self.open_citation_dialog(db, fmt, ui, wf, old, is_new, note, now_ms)
            }
            AfterAction::BibAfterEditConfirm { .. } => {
                let wires: Vec<WireField> = serde_json::from_value(data).unwrap_or_default();
                self.handle_bib_after_fields(db, fmt, wires, now_ms)
            }
            AfterAction::BibAfterCheckCanInsert => {
                if !data.as_bool().unwrap_or(false) {
                    return self.trigger_alert_or_finish(
                        "Citations cannot be inserted at the current cursor position.".to_owned(),
                        now_ms,
                    );
                }
                let tx = self.tx.as_mut().unwrap();
                let doc_id = tx.info.document_id.clone();
                let ft = tx.prefs.field_type.clone();
                tx.pending_after = AfterAction::BibAfterCursorInField;
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Document.cursorInField".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::String(ft)],
                })
            }
            AfterAction::BibAfterCursorInField => {
                let tx = self.tx.as_mut().unwrap();
                let doc_id = tx.info.document_id.clone();
                if !data.is_null()
                    && let Ok(at) = serde_json::from_value::<WireField>(data)
                {
                    tx.pending_after = AfterAction::BibAfterReplaceAlert { at };
                    tx.last_command_sent_ms = now_ms;
                    return StepOutput::ClientCommand(ClientCommand {
                        command: "Document.displayAlert".to_owned(),
                        arguments: vec![
                            Value::String(doc_id),
                            Value::String("Replace the selected field with a bibliography?".to_owned()),
                            Value::from(ICON_STOP),
                            Value::from(BTN_OK_CANCEL),
                        ],
                    });
                }
                let ft = tx.prefs.field_type.clone();
                tx.pending_after = AfterAction::BibAfterReplaceAlert {
                    at: WireField {
                        id: String::new(),
                        code: String::new(),
                        text: String::new(),
                        note_index: None,
                        note_type: None,
                        adjacent: None,
                    },
                };
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Document.insertField".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::String(ft), Value::from(0)],
                })
            }
            AfterAction::BibAfterReplaceAlert { at } => {
                let target = if at.id.is_empty() {
                    serde_json::from_value::<WireField>(data).unwrap_or(at)
                } else {
                    if !truthy_number(&data) {
                        return self.save_and_finish(now_ms);
                    }
                    at
                };
                let tx = self.tx.as_mut().unwrap();
                let doc_id = tx.info.document_id.clone();
                tx.prefs.has_bibliography = true;
                tx.pending_after = AfterAction::BibEditorAfterUpdate {
                    bf_id: String::new(),
                };
                tx.last_command_sent_ms = now_ms;
                StepOutput::ClientCommand(ClientCommand {
                    command: "Field.setCode".to_owned(),
                    arguments: vec![
                        Value::String(doc_id),
                        Value::String(target.id),
                        Value::String("BIBL {\"uncited\":[],\"omitted\":[],\"custom\":[]} CSL_BIBLIOGRAPHY".to_owned()),
                    ],
                })
            }
            AfterAction::BibEditorAfterFields => {
                let wires: Vec<WireField> = serde_json::from_value(data).unwrap_or_default();
                let fields = parse_wire_fields(wires);
                let wanted = self.bib_editor_field_id.clone();
                let bib_idx = fields
                    .iter()
                    .position(|f| f.kind == FieldKind::Bibl && f.wire.id == wanted)
                    .or_else(|| fields.iter().position(|f| f.kind == FieldKind::Bibl));
                let Some(bib_idx) = bib_idx else {
                    return self.save_and_finish(now_ms);
                };
                let item_indices: Vec<usize> = fields
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.kind == FieldKind::Item)
                    .map(|(i, _)| i)
                    .collect();
                let (style_id, locale, doc_id) = {
                    let tx = self.tx.as_ref().unwrap();
                    (
                        style_url_to_id(&tx.prefs.style_id),
                        tx.prefs.locale.clone(),
                        tx.info.document_id.clone(),
                    )
                };
                let lib = IntegrationLibrary::new(db);
                let bd = fields[bib_idx].bibl.as_ref();
                let out = match prepare_and_format(
                    db,
                    fmt,
                    &lib,
                    &doc_id,
                    &style_id,
                    &locale,
                    &fields,
                    &item_indices,
                    bd,
                ) {
                    Ok((_, _, out)) => out,
                    Err(e) => {
                        return self.trigger_alert_or_finish(
                            format!("Zinc could not complete the command. {e}"),
                            now_ms,
                        );
                    }
                };
                let mut cited: BTreeSet<String> = BTreeSet::new();
                for &fi in &item_indices {
                    if let Some(c) = fields[fi].cite.as_ref() {
                        for ci in &c.citation_items {
                            if let Ok(Some(r)) = lib.resolve(db, ci) {
                                cited.insert(r.csl_id);
                            }
                        }
                    }
                }
                let mut uncited: BTreeSet<String> = BTreeSet::new();
                if let Some(b) = bd {
                    for u in &b.uncited {
                        let ci = CitationItem {
                            id: Value::String(String::new()),
                            uris: uri_list(u),
                            item_data: None,
                            locator: None,
                            label: None,
                            prefix: None,
                            suffix: None,
                            suppress_author: None,
                            author_only: None,
                            extra: Map::new(),
                        };
                        if let Ok(Some(r)) = lib.resolve(db, &ci) {
                            uncited.insert(r.csl_id);
                        }
                    }
                }
                let mut entries: Vec<BibliographyDialogEntry> = Vec::new();
                if let Some(bib) = out.bibliography.as_ref() {
                    for e in &bib.all {
                        let id = e.ids.first().cloned().unwrap_or_default();
                        let key = if id.is_empty() {
                            None
                        } else {
                            lib.get(db, &id).ok().flatten().map(|_| id.clone())
                        };
                        entries.push(BibliographyDialogEntry {
                            id,
                            key,
                            text: runs_to_plain(&e.runs),
                            default_text: runs_to_plain(&e.default_runs),
                            cited: e.ids.iter().any(|i| cited.contains(i)),
                            uncited: e.ids.iter().any(|i| uncited.contains(i)),
                            omitted: e.omitted,
                            custom: e.custom,
                        });
                    }
                }
                self.bib_editor_field_id = fields[bib_idx].wire.id.clone();
                self.bib_editor_cited = cited;
                let req = BibliographyDialog { entries };
                if let Some(u) = ui {
                    let choice = u.bibliography(&req);
                    return self.apply_bibliography_choice(db, choice, now_ms);
                }
                if self.ui_available(false, now_ms) {
                    let dlg = PendingDialogInfo {
                        id: new_citation_id(),
                        kind: DialogKind::Bibliography,
                        payload: serde_json::to_value(&req).unwrap_or(Value::Null),
                        secret: random_id(24),
                        created_at_ms: now_ms,
                    };
                    self.pending_dialog = Some(dlg.clone());
                    self.tx.as_mut().unwrap().wait_kind = WaitKind::Dialog;
                    return StepOutput::WaitingForDialog(dlg);
                }
                self.bibliography_editor_missing(now_ms)
            }
            AfterAction::BibEditorAfterUpdate { bf_id } => {
                if bf_id.is_empty() {
                    // Creating new bibl finished Field.setCode -> update!
                    let tx = self.tx.as_ref().unwrap();
                    let mode = if tx.prefs.delay_citation_updates {
                        UpdateMode::Reset
                    } else {
                        UpdateMode::Normal
                    };
                    return self.start_update(
                        db,
                        fmt,
                        mode,
                        true,
                        false,
                        UpdateReturnTarget::SaveAndFinish,
                        now_ms,
                    );
                }
                if self.tx.as_ref().unwrap().queue.is_empty() {
                    // Finished Field.setCode from editBibliography -> now run update
                    return self.start_update(
                        db,
                        fmt,
                        UpdateMode::Normal,
                        true,
                        false,
                        UpdateReturnTarget::SaveAndFinish,
                        now_ms,
                    );
                }
                self.drain_queue_or_save(now_ms)
            }
            _ => {
                let _ = ui.as_deref_mut();
                self.finish_cleanup_step(now_ms)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_citation_dialog(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        field: WireField,
        old: Option<CitationData>,
        is_new: bool,
        note: bool,
        now_ms: i64,
    ) -> StepOutput {
        let style_id = {
            let tx = self.tx.as_mut().unwrap();
            tx.cite_field = Some(field);
            tx.cite_old = old.clone();
            tx.cite_is_new = is_new;
            tx.cite_note = note;
            tx.prefs.style_id.clone()
        };

        let lib = IntegrationLibrary::new(db);
        let dialog_items = build_dialog_items(&lib, db, old.as_ref());
        let req = CitationDialog {
            is_note: note,
            items: dialog_items,
            unsorted: old
                .as_ref()
                .and_then(|o| o.properties.unsorted)
                .unwrap_or(false),
            style: style_url_to_id(&style_id),
        };
        if let Some(choice) = self.tx.as_mut().and_then(|tx| tx.picked.take()) {
            return self.apply_citation_choice(db, fmt, Some(choice), now_ms);
        }
        if let Some(u) = ui {
            let choice = u.citation(&req);
            return self.apply_citation_choice(db, fmt, choice, now_ms);
        }
        if self.ui_available(false, now_ms) {
            let dlg = PendingDialogInfo {
                id: new_citation_id(),
                kind: DialogKind::Citation,
                payload: serde_json::to_value(&req).unwrap_or(Value::Null),
                secret: random_id(24),
                created_at_ms: now_ms,
            };
            self.pending_dialog = Some(dlg.clone());
            self.tx.as_mut().unwrap().wait_kind = WaitKind::Dialog;
            return StepOutput::WaitingForDialog(dlg);
        }
        self.citation_dialog_missing(now_ms)
    }

    fn bibliography_editor_missing(&mut self, now_ms: i64) -> StepOutput {
        // A cancelled command still writes the document data (see UserCancelled in the TypeScript core)
        let tx = self.tx.as_mut().unwrap();
        let doc_id = tx.info.document_id.clone();
        tx.pending_after = AfterAction::SaveAndFinish;
        tx.last_command_sent_ms = now_ms;
        StepOutput::ClientCommand(ClientCommand {
            command: "Document.displayAlert".to_owned(),
            arguments: vec![
                Value::String(doc_id),
                Value::String("Zinc is not showing its bibliography editor. Open Zinc and try again.".to_owned()),
                Value::from(ICON_STOP),
                Value::from(BTN_OK),
            ],
        })
    }

    fn citation_dialog_missing(&mut self, now_ms: i64) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        let doc_id = tx.info.document_id.clone();
        // A cancelled command still writes the document data, like Zotero does
        if tx.cite_is_new
            && let Some(field) = tx.cite_field.as_ref()
        {
            tx.queue.push((
                ClientCommand {
                    command: "Field.delete".to_owned(),
                    arguments: vec![Value::String(doc_id.clone()), Value::String(field.id.clone())],
                },
                AfterAction::SaveAndFinish,
            ));
            tx.pending_after = AfterAction::Finish;
        } else {
            tx.pending_after = AfterAction::SaveAndFinish;
        }
        tx.last_command_sent_ms = now_ms;
        StepOutput::ClientCommand(ClientCommand {
            command: "Document.displayAlert".to_owned(),
            arguments: vec![
                Value::String(doc_id),
                Value::String("Zinc is not showing its citation dialog. Open Zinc and try again.".to_owned()),
                Value::from(ICON_STOP),
                Value::from(BTN_OK),
            ],
        })
    }

    fn apply_citation_choice(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        choice: Option<CitationChoice>,
        now_ms: i64,
    ) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        let field = tx.cite_field.clone().unwrap();
        let old = tx.cite_old.clone();
        let is_new = tx.cite_is_new;
        let note = tx.cite_note;
        let doc_id = tx.info.document_id.clone();

        let Some(ch) = choice.filter(|c| !c.items.is_empty()) else {
            if is_new {
                tx.pending_after = AfterAction::SaveAndFinish;
                tx.last_command_sent_ms = now_ms;
                return StepOutput::ClientCommand(ClientCommand {
                    command: "Field.delete".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::String(field.id)],
                });
            }
            return self.save_and_finish(now_ms);
        };

        let lib = IntegrationLibrary::new(db);
        if note {
            let key = ch.items[0].key.as_deref();
            let html = key
                .and_then(|k| lib.get(db, k).ok().flatten())
                .and_then(|v| v.get("note").and_then(Value::as_str).map(str::to_owned));
            tx.queue.push((
                ClientCommand {
                    command: "Field.delete".to_owned(),
                    arguments: vec![Value::String(doc_id.clone()), Value::String(field.id)],
                },
                AfterAction::Finish,
            ));
            if let Some(note_html) = html.filter(|s| !s.is_empty()) {
                let stripped = strip_citation_spans(&note_html);
                let wrapped = if stripped.trim_start().starts_with("<html>") {
                    stripped
                } else {
                    format!("<html><body>{stripped}</body></html>")
                };
                tx.queue.push((
                    ClientCommand {
                        command: "Document.insertText".to_owned(),
                        arguments: vec![Value::String(doc_id), Value::String(wrapped)],
                    },
                    AfterAction::SaveAndFinish,
                ));
            } else {
                tx.queue.push((
                    ClientCommand {
                        command: "Document.displayAlert".to_owned(),
                        arguments: vec![
                            Value::String(doc_id),
                            Value::String("Choose a Zotero note to insert.".to_owned()),
                            Value::from(ICON_STOP),
                            Value::from(BTN_OK),
                        ],
                    },
                    AfterAction::Finish,
                ));
            }
            return self.drain_queue_or_save(now_ms);
        }

        let data = match build_citation_data(&lib, db, &ch, old.as_ref()) {
            Ok(d) => d,
            Err(msg) => return self.trigger_alert_or_finish(msg, now_ms),
        };
        if data.citation_items.is_empty() {
            if is_new {
                tx.pending_after = AfterAction::SaveAndFinish;
                tx.last_command_sent_ms = now_ms;
                return StepOutput::ClientCommand(ClientCommand {
                    command: "Field.delete".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::String(field.id)],
                });
            }
            return self.save_and_finish(now_ms);
        }

        if tx.prefs.delay_citation_updates {
            let mut data = data;
            let style_id = style_url_to_id(&tx.prefs.style_id);
            let is_note_style = fmt
                .resolve_style(&style_id)
                .map(|s| s.xclass == "note")
                .unwrap_or(false);
            let mut csl_by_id = BTreeMap::new();
            let mut dc_items = Vec::with_capacity(data.citation_items.len());
            for ci in &data.citation_items {
                if let Ok(Some(r)) = lib.resolve(db, ci) {
                    csl_by_id.insert(r.csl_id.clone(), r.csl);
                    dc_items.push(DocCitationItemInput {
                        id: r.csl_id,
                        locator: ci.locator.clone(),
                        label: ci
                            .locator
                            .as_ref()
                            .map(|_| ci.label.clone().unwrap_or_else(|| "page".to_owned())),
                        prefix: ci.prefix.clone(),
                        suffix: ci.suffix.clone(),
                        suppress_author: ci.suppress_author,
                        author_only: ci.author_only,
                    });
                }
            }
            let dc = DocCitationInput {
                citation_id: "d".to_owned(),
                note_index: usize::from(is_note_style),
                items: dc_items,
                unsorted: data.properties.unsorted == Some(true),
            };
            let runs = fmt
                .format_single(&style_id, &tx.prefs.locale, &dc, &csl_by_id)
                .unwrap_or_else(|_| {
                    vec![Run {
                        t: "{Citation}".to_owned(),
                        ..Default::default()
                    }]
                });
            let formatted = if tx.info.output_format == "rtf" {
                runs_to_rtf(&runs)
            } else {
                runs_to_html(&runs)
            };
            let plain = runs_to_plain(&runs);
            let is_rich = runs_need_rich(&runs);
            let (wire_text, wire_is_rich) = if tx.info.output_format == "rtf" {
                if is_rich {
                    (format!("{{\\rtf {formatted}}}"), true)
                } else {
                    (plain.clone(), false)
                }
            } else if is_rich || plain.contains(['<', '>', '&']) {
                (formatted.clone(), true)
            } else {
                (plain.clone(), false)
            };
            data.properties.formatted_citation = Some(formatted);
            data.properties.plain_citation = Some(plain);
            let code = format_prefixed_json("ITEM CSL_CITATION ", &data, "");
            tx.queue.push((
                ClientCommand {
                    command: "Field.setText".to_owned(),
                    arguments: vec![
                        Value::String(doc_id.clone()),
                        Value::String(field.id.clone()),
                        Value::String(wire_text),
                        Value::Bool(wire_is_rich),
                    ],
                },
                AfterAction::Finish,
            ));
            tx.queue.push((
                ClientCommand {
                    command: "Field.setCode".to_owned(),
                    arguments: vec![
                        Value::String(doc_id),
                        Value::String(field.id),
                        Value::String(code),
                    ],
                },
                AfterAction::SaveAndFinish,
            ));
            return self.drain_queue_or_save(now_ms);
        }

        let code = format!(
            "ITEM CSL_CITATION {}",
            serde_json::to_string(&data).unwrap_or_else(|_| "{}".to_owned())
        );
        tx.pending_after = AfterAction::UpdateLoop;
        tx.last_command_sent_ms = now_ms;
        // Wait: after Field.setCode, call update(Normal, ignore_edits=true)
        tx.pending_after = AfterAction::Finish; // we override via queue? No, let's set a clean marker:
        tx.pending_after = AfterAction::BibAfterInsert;
        // Let's avoid overloading BibAfterInsert — let's use `tx.update_return` and `tx.queue` cleanly!
        // Specifically: push Field.setCode, and handle in UpdateState or dedicated branch:
        tx.pending_after = AfterAction::WaitAlertThenFinish; // wait no! Let's add `CiteAfterSetCode`? Let's keep `AfterAction` clean by running `Field.setCode` via `update_state`? Even simpler: let's add `CiteAfterSetCode`!
        let _ = code;
        self.send_cite_set_code(field.id, data, now_ms)
    }

    fn send_cite_set_code(
        &mut self,
        field_id: String,
        data: CitationData,
        now_ms: i64,
    ) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        let doc_id = tx.info.document_id.clone();
        let code = format_prefixed_json("ITEM CSL_CITATION ", &data, "");
        // Put update_state in initial `ItemsCheckEdit`? No, we need `getFields` AFTER `setCode` completes!
        // Let's use `tx.update_state = Some(...)` with `stage = Done`? No, let's use a 1-item queue and `AfterAction::UpdateAfterCiteSetCode`? Let's check `AfterAction` above: we didn't declare `UpdateAfterCiteSetCode`, wait — we are writing this file right now, we CAN use `AfterAction::UpdateLoop` if we check `old_prefs_for_set` or we can declare `CiteAfterSetCode`! Let's just handle `AfterAction::UpdateLoop` uniformly for calling `start_update(Normal, false, true, SaveAndFinish)` vs `setDocPrefs` (`Reset, true, true`) by storing `(mode, force_bibl, ignore_edits)` on `tx`!
        tx.pending_after = AfterAction::UpdateLoop;
        tx.cite_is_new = false; // means Normal(false, true) vs setDocPrefs(Reset, true, true)
        tx.old_prefs_for_set = None;
        tx.last_command_sent_ms = now_ms;
        StepOutput::ClientCommand(ClientCommand {
            command: "Field.setCode".to_owned(),
            arguments: vec![
                Value::String(doc_id),
                Value::String(field_id),
                Value::String(code),
            ],
        })
    }

    fn queue_remove_codes_and_confirm(
        &mut self,
        wires: Vec<WireField>,
        now_ms: i64,
    ) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        let doc_id = tx.info.document_id.clone();
        for w in wires.into_iter().rev() {
            tx.queue.push((
                ClientCommand {
                    command: "Field.removeCode".to_owned(),
                    arguments: vec![Value::String(doc_id.clone()), Value::String(w.id)],
                },
                AfterAction::Finish,
            ));
        }
        tx.pending_after = AfterAction::AfterRemoveCodesConfirm;
        tx.last_command_sent_ms = now_ms;
        StepOutput::ClientCommand(ClientCommand {
            command: "Document.displayAlert".to_owned(),
            arguments: vec![
                Value::String(doc_id),
                Value::String("Are you sure you want to unlink citations? This prevents Zotero from updating citations and bibliographies in this document.".to_owned()),
                Value::from(ICON_WARNING),
                Value::from(BTN_OK_CANCEL),
            ],
        })
    }

    fn handle_bib_after_fields(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        wires: Vec<WireField>,
        now_ms: i64,
    ) -> StepOutput {
        let parsed = parse_wire_fields(wires);
        let existing = parsed
            .iter()
            .rev()
            .find(|f| f.kind == FieldKind::Bibl)
            .map(|f| f.wire.clone());
        let command = self.tx.as_ref().unwrap().command.clone();
        let mode_edit = command == "editBibliography" || command == "addEditBibliography";
        let mode_create = command == "addBibliography" || command == "addEditBibliography";
        if let Some(ref bf) = existing
            && mode_edit
        {
            self.bib_editor_field_id = bf.id.clone();
            return self.start_update(
                db,
                fmt,
                UpdateMode::Normal,
                false,
                false,
                UpdateReturnTarget::BibEditor { bf_id_idx: 0 },
                now_ms,
            );
        }
        if existing.is_none() && !mode_create {
            return self.trigger_alert_or_finish(
                "To edit a bibliography, you must first insert one.".to_owned(),
                now_ms,
            );
        }
        let tx = self.tx.as_mut().unwrap();
        let doc_id = tx.info.document_id.clone();
        let ft = tx.prefs.field_type.clone();
        tx.pending_after = AfterAction::BibAfterCheckCanInsert;
        tx.last_command_sent_ms = now_ms;
        StepOutput::ClientCommand(ClientCommand {
            command: "Document.canInsertField".to_owned(),
            arguments: vec![Value::String(doc_id), Value::String(ft)],
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn init_update_state(
        &mut self,
        mode: UpdateMode,
        force_bibliography: bool,
        ignore_edits: bool,
        ret: UpdateReturnTarget,
    ) {
        let tx = self.tx.as_mut().unwrap();
        tx.pending_after = AfterAction::UpdateLoop;
        tx.update_return = ret;
        tx.update_state = Some(UpdateState {
            mode,
            force_bibliography,
            ignore_edits,
            fields: Vec::new(),
            active_indices: Vec::new(),
            live_bibl_indices: Vec::new(),
            to_delete: BTreeSet::new(),
            to_remove_code: BTreeSet::new(),
            doc_citations: Vec::new(),
            formatted_citations: BTreeMap::new(),
            bibliography: None,
            lib: None,
            item_rev_pos: 0,
            bibl_rev_pos: 0,
            remove_list: Vec::new(),
            delete_list: Vec::new(),
            stage: UpdateStage::ItemsCheckEdit,
            pending_field_text: None,
            pending_props: None,
            pending_code: None,
            pending_edited: false,
            pending_set_text_only: false,
            awaiting_texts: false,
            batch: Vec::new(),
            awaiting_batch_write: false,
            bib_style_changed: false,
            pending_doc_copy: None,
            keep_list: false,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn start_update_with_wires(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        mode: UpdateMode,
        force_bibliography: bool,
        ignore_edits: bool,
        ret: UpdateReturnTarget,
        wires: Vec<WireField>,
        now_ms: i64,
    ) -> StepOutput {
        self.init_update_state(mode, force_bibliography, ignore_edits, ret);
        self.process_initial_update_wires(db, fmt, ui, wires, now_ms)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_update(
        &mut self,
        _db: &dyn SqlBackend,
        _fmt: &dyn IntegrationFormatter,
        mode: UpdateMode,
        force_bibliography: bool,
        ignore_edits: bool,
        ret: UpdateReturnTarget,
        now_ms: i64,
    ) -> StepOutput {
        self.init_update_state(mode, force_bibliography, ignore_edits, ret);
        let tx = self.tx.as_mut().unwrap();
        let doc_id = tx.info.document_id.clone();
        let ft = if tx.prefs.field_type.is_empty() {
            "Field".to_owned()
        } else {
            tx.prefs.field_type.clone()
        };
        tx.last_command_sent_ms = now_ms;
        let mut arguments = vec![Value::String(doc_id), Value::String(ft)];
        if tx.client.codes_only && mode == UpdateMode::Normal {
            arguments.push(Value::from("codesOnly"));
        }
        StepOutput::ClientCommand(ClientCommand {
            command: "Document.getFields".to_owned(),
            arguments,
        })
    }

    fn step_update(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        data: Value,
        now_ms: i64,
    ) -> StepOutput {
        let is_initial = self
            .tx
            .as_ref()
            .unwrap()
            .update_state
            .as_ref()
            .unwrap()
            .fields
            .is_empty()
            && self
                .tx
                .as_ref()
                .unwrap()
                .update_state
                .as_ref()
                .unwrap()
                .stage
                == UpdateStage::ItemsCheckEdit;

        if is_initial {
            let wires: Vec<WireField> = serde_json::from_value(data).unwrap_or_default();
            return self.process_initial_update_wires(db, fmt, ui, wires, now_ms);
        }

        let tx = self.tx.as_mut().unwrap();
        let st = tx.update_state.as_mut().unwrap();
        if st.awaiting_texts {
            // `Document.getFieldTexts`: {field id: visible text}
            st.awaiting_texts = false;
            for f in &mut st.fields {
                if let Some(text) = data.get(&f.wire.id).and_then(Value::as_str) {
                    text.clone_into(&mut f.wire.text);
                }
            }
            return self.advance_update_loop(db, fmt, ui, None, now_ms);
        }

        self.advance_update_loop(db, fmt, ui, Some(data), now_ms)
    }

    fn process_initial_update_wires(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        wires: Vec<WireField>,
        now_ms: i64,
    ) -> StepOutput {
        let mut fields = parse_wire_fields(wires);
        let mut item_indices = Vec::with_capacity(fields.len());
        let mut bibl_indices = Vec::new();
        for (idx, f) in fields.iter().enumerate() {
            match f.kind {
                FieldKind::Item => item_indices.push(idx),
                FieldKind::Bibl => bibl_indices.push(idx),
                FieldKind::Other => {}
            }
        }
        if item_indices.is_empty() && bibl_indices.is_empty() {
            self.tx.as_mut().unwrap().update_state = None;
            return self.finish_update_return(db, fmt, ui, now_ms);
        }

        let st = self.tx.as_mut().unwrap().update_state.as_mut().unwrap();
        let mut live_bibl_indices = Vec::with_capacity(bibl_indices.len());
        for &bi in &bibl_indices {
            if st.mode != UpdateMode::Normal && fields[bi].wire.text.trim().is_empty() {
                st.to_remove_code.insert(bi);
            } else {
                live_bibl_indices.push(bi);
            }
        }

        if st.mode == UpdateMode::Refresh {
            let mut run: Vec<usize> = Vec::new();
            for &ii in &item_indices {
                if fields[ii]
                    .cite
                    .as_ref()
                    .is_some_and(|c| c.properties.dont_update == Some(true))
                {
                    for &r in &run {
                        st.to_delete.remove(&r);
                    }
                    run.clear();
                    continue;
                }
                if fields[ii].wire.is_adjacent() {
                    run.push(ii);
                    st.to_delete.insert(ii);
                    continue;
                }
                if !run.is_empty() {
                    let mut others = Vec::with_capacity(run.len());
                    for &ri in &run {
                        if let Some(cite) = fields[ri].cite.clone() {
                            others.push(cite);
                        }
                    }
                    let mut other_refs = Vec::with_capacity(others.len());
                    for other in &others {
                        other_refs.push(other);
                    }
                    if let Some(ref mut cur_cite) = fields[ii].cite {
                        let merged = merge_citation_data(cur_cite, &other_refs);
                        cur_cite.citation_items = merged.citation_items;
                    }
                    run.clear();
                }
            }
            for r in run {
                st.to_delete.remove(&r);
            }
        }

        let active_indices: Vec<usize> = item_indices
            .into_iter()
            .filter(|i| !st.to_delete.contains(i))
            .collect();
        let bd = live_bibl_indices
            .first()
            .and_then(|&bi| fields[bi].bibl.as_ref());
        let lib = IntegrationLibrary::new(db);
        let style_id = style_url_to_id(&self.tx.as_ref().unwrap().prefs.style_id);
        let locale = self.tx.as_ref().unwrap().prefs.locale.clone();
        let doc_id = self.tx.as_ref().unwrap().info.document_id.clone();

        let (style_info, doc_citations, fmt_out) = match prepare_and_format(
            db,
            fmt,
            &lib,
            &doc_id,
            &style_id,
            &locale,
            &fields,
            &active_indices,
            bd,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.tx.as_mut().unwrap().update_state = None;
                return self.trigger_alert_or_finish(
                    format!("Zinc could not complete the command. {e}"),
                    now_ms,
                );
            }
        };

        let tx = self.tx.as_mut().unwrap();
        tx.prefs.has_bibliography = style_info.has_bibliography && !live_bibl_indices.is_empty();
        let st = tx.update_state.as_mut().unwrap();
        st.fields = fields;
        st.active_indices = active_indices;
        st.live_bibl_indices = live_bibl_indices;
        st.doc_citations = doc_citations;
        st.formatted_citations = fmt_out.citations;
        st.bibliography = fmt_out.bibliography;
        st.lib = Some(lib);
        st.item_rev_pos = st.active_indices.len();
        st.bibl_rev_pos = st.live_bibl_indices.len();
        st.remove_list = st.to_remove_code.iter().copied().rev().collect();
        st.delete_list = st.to_delete.iter().copied().rev().collect();
        st.stage = UpdateStage::ItemsCheckEdit;
        if tx.client.codes_only && st.mode == UpdateMode::Normal {
            // the client sent no texts: ask for those of the fields about to be written (where a citation the user
            // typed into has to be noticed), and take every other field's text to be what was written
            let output_format = tx.info.output_format.clone();
            let uri_base = tx.uri_base.clone();
            let mut wanted = Vec::new();
            for pos in 0..st.active_indices.len() {
                let fi = st.active_indices[pos];
                let props = st.fields[fi].cite.as_ref().unwrap().properties.clone();
                let plain = props.plain_citation.clone().unwrap_or_default();
                let after = item_after_update(st, db, pos, props, false, &output_format, &uri_base);
                let wire = &mut st.fields[fi].wire;
                if !plain.is_empty() && (after.text.is_some() || !same_code(&after.code, wire.code.trim())) {
                    wanted.push(Value::String(wire.id.clone()));
                }
                wire.text = plain;
            }
            wanted.extend(
                st.live_bibl_indices
                    .iter()
                    .map(|&bi| Value::String(st.fields[bi].wire.id.clone())),
            );
            if !wanted.is_empty() {
                st.awaiting_texts = true;
                tx.last_command_sent_ms = now_ms;
                return StepOutput::ClientCommand(ClientCommand {
                    command: "Document.getFieldTexts".to_owned(),
                    arguments: vec![Value::String(doc_id), Value::Array(wanted)],
                });
            }
        }
        self.advance_update_loop(db, fmt, ui, None, now_ms)
    }

    fn advance_update_loop(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        last_answer: Option<Value>,
        now_ms: i64,
    ) -> StepOutput {
        loop {
            let doc_copies = &mut self.doc_copies;
            let tx = self.tx.as_mut().unwrap();
            let doc_id = tx.info.document_id.clone();
            let output_format = tx.info.output_format.clone();
            let uri_base = tx.uri_base.clone();
            let bib_style_set = tx.prefs.bibliography_style_has_been_set;
            let batched = tx.client.batch_write;
            let st = tx.update_state.as_mut().unwrap();

            match st.stage {
                UpdateStage::ItemsCheckEdit => {
                    if st.item_rev_pos == 0 {
                        st.stage = UpdateStage::BiblsCheckEdit;
                        continue;
                    }
                    let pos = st.item_rev_pos - 1;
                    let fi = st.active_indices[pos];
                    let f = &st.fields[fi];
                    let cite = f.cite.as_ref().unwrap();
                    let props = cite.properties.clone();
                    let edited = is_hand_edited(&props, &f.wire.text)
                        && props.dont_update != Some(true);
                    st.pending_edited = edited;
                    st.pending_props = Some(props.clone());

                    if edited && st.mode != UpdateMode::Reset && !st.ignore_edits {
                        st.stage = UpdateStage::ItemsSelectWait;
                        let fid = f.wire.id.clone();
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Field.select".to_owned(),
                            arguments: vec![Value::String(doc_id), Value::String(fid)],
                        });
                    }
                    st.stage = UpdateStage::ItemsSetText;
                }
                UpdateStage::ItemsSelectWait => {
                    // Field.select finished -> displayAlert
                    let pos = st.item_rev_pos - 1;
                    let fi = st.active_indices[pos];
                    let f = &st.fields[fi];
                    let orig = st
                        .pending_props
                        .as_ref()
                        .and_then(|p| p.plain_citation.as_deref())
                        .unwrap_or("");
                    let msg = format!(
                        "The citation was edited since Zotero created it. Do you want to keep your changes?\n\nOriginal: {orig}\nModified: {}",
                        f.wire.text
                    );
                    st.stage = UpdateStage::ItemsAlertWait;
                    tx.last_command_sent_ms = now_ms;
                    return StepOutput::ClientCommand(ClientCommand {
                        command: "Document.displayAlert".to_owned(),
                        arguments: vec![
                            Value::String(doc_id),
                            Value::String(msg),
                            Value::from(ICON_CAUTION),
                            Value::from(BTN_YES_NO),
                        ],
                    });
                }
                UpdateStage::ItemsAlertWait => {
                    if last_answer.as_ref().is_some_and(truthy_number)
                        && let Some(ref mut p) = st.pending_props
                    {
                        p.dont_update = Some(true);
                    }
                    st.stage = UpdateStage::ItemsSetText;
                }
                UpdateStage::ItemsSetText => {
                    let pos = st.item_rev_pos - 1;
                    let fi = st.active_indices[pos];
                    let props = st.pending_props.take().unwrap();
                    let edited = st.pending_edited;
                    let after = item_after_update(st, db, pos, props, edited, &output_format, &uri_base);
                    let f = &st.fields[fi];
                    let fid = f.wire.id.clone();
                    let code_changed = !same_code(&after.code, f.wire.code.trim());
                    if batched {
                        if code_changed || after.text.is_some() {
                            let mut write = json!({
                                "id": fid,
                                "expectCode": f.wire.code,
                                // never written blind: the client compares what the field shows before it writes
                                "expectText": f.cite.as_ref().and_then(|c| c.properties.plain_citation.as_ref())
                                    .map(|_| f.wire.text.clone()),
                            });
                            if code_changed {
                                write["code"] = Value::String(after.code);
                            }
                            if let Some((text, rich)) = after.text {
                                write["text"] = Value::String(text);
                                write["isRich"] = Value::Bool(rich);
                                write["runs"] = serde_json::to_value(&after.runs).unwrap_or(Value::Null);
                            }
                            st.batch.push(write);
                        }
                        st.item_rev_pos -= 1;
                        st.stage = UpdateStage::ItemsCheckEdit;
                        continue;
                    }
                    st.pending_set_text_only = after.text.is_some() && !code_changed;
                    st.pending_code = code_changed.then_some(after.code);
                    st.stage = UpdateStage::ItemsSetCode;

                    if let Some((wt, wire_is_rich)) = after.text {
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Field.setText".to_owned(),
                            arguments: vec![
                                Value::String(doc_id),
                                Value::String(fid),
                                Value::String(wt),
                                Value::Bool(wire_is_rich),
                            ],
                        });
                    }
                }
                UpdateStage::ItemsSetCode => {
                    let pos = st.item_rev_pos - 1;
                    let fi = st.active_indices[pos];
                    let fid = st.fields[fi].wire.id.clone();
                    st.item_rev_pos -= 1;
                    st.stage = UpdateStage::ItemsCheckEdit;
                    if let Some(code) = st.pending_code.take() {
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Field.setCode".to_owned(),
                            arguments: vec![
                                Value::String(doc_id),
                                Value::String(fid),
                                Value::String(code),
                            ],
                        });
                    }
                }
                UpdateStage::BiblsCheckEdit => {
                    if st.bibl_rev_pos == 0 {
                        st.stage = UpdateStage::RemoveCodes;
                        continue;
                    }
                    let f = &st.fields[st.live_bibl_indices[st.bibl_rev_pos - 1]];
                    let extra = f.bibl.as_ref().map(|b| &b.extra);
                    let written = extra.and_then(|e| e.get(LIST_TEXT_KEY)).and_then(Value::as_str);
                    let kept = extra.is_some_and(|e| e.contains_key(LIST_KEPT_KEY));
                    let shown = list_fingerprint(&f.wire.text);
                    let new = st
                        .bibliography
                        .as_ref()
                        .and_then(|b| list_fingerprint(&runs_to_plain(&bibliography_runs(b))));
                    // asked only when the list is about to change, and only when it is known what was written
                    let edited = written.is_some() && shown.is_some() && shown.as_deref() != written && shown != new;
                    st.keep_list = kept && st.mode != UpdateMode::Refresh;
                    st.stage = UpdateStage::BiblsSetCode;
                    if edited && !st.keep_list {
                        let fid = f.wire.id.clone();
                        st.stage = UpdateStage::BiblsSelectWait;
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Field.select".to_owned(),
                            arguments: vec![Value::String(doc_id), Value::String(fid)],
                        });
                    }
                }
                UpdateStage::BiblsSelectWait => {
                    st.stage = UpdateStage::BiblsAlertWait;
                    tx.last_command_sent_ms = now_ms;
                    return StepOutput::ClientCommand(ClientCommand {
                        command: "Document.displayAlert".to_owned(),
                        arguments: vec![
                            Value::String(doc_id),
                            Value::String(LIST_QUESTION.to_owned()),
                            Value::from(ICON_CAUTION),
                            Value::from(BTN_YES_NO),
                        ],
                    });
                }
                UpdateStage::BiblsAlertWait => {
                    st.keep_list = last_answer.as_ref().is_some_and(truthy_number);
                    st.stage = UpdateStage::BiblsSetCode;
                }
                UpdateStage::BiblsSetCode => {
                    let bi = st.live_bibl_indices[st.bibl_rev_pos - 1];
                    let b = &st.fields[bi];
                    let code = b.bibl.as_ref().map_or_else(
                        || "BIBL {} CSL_BIBLIOGRAPHY".to_owned(),
                        |bd| {
                            let mut bd = bd.clone();
                            if st.keep_list {
                                bd.extra.insert(LIST_KEPT_KEY.to_owned(), Value::Bool(true));
                            } else {
                                bd.extra.remove(LIST_KEPT_KEY);
                                let new = st
                                    .bibliography
                                    .as_ref()
                                    .and_then(|b| list_fingerprint(&runs_to_plain(&bibliography_runs(b))));
                                match new {
                                    Some(print) => bd.extra.insert(LIST_TEXT_KEY.to_owned(), Value::String(print)),
                                    None => bd.extra.remove(LIST_TEXT_KEY),
                                };
                            }
                            format_prefixed_json("BIBL ", &bd, " CSL_BIBLIOGRAPHY")
                        },
                    );
                    let fid = b.wire.id.clone();
                    let need_code = st.force_bibliography || !same_code(&code, b.wire.code.trim());
                    st.stage = UpdateStage::BiblsSetStyle;
                    if batched {
                        st.pending_code = need_code.then_some(code);
                    } else if need_code {
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Field.setCode".to_owned(),
                            arguments: vec![
                                Value::String(doc_id),
                                Value::String(fid),
                                Value::String(code),
                            ],
                        });
                    }
                }
                UpdateStage::BiblsSetStyle => {
                    if st.bibliography.is_none() {
                        st.stage = UpdateStage::BiblsSetText;
                        continue;
                    }
                    let bib = st.bibliography.as_ref().unwrap();
                    st.stage = UpdateStage::BiblsSetText;
                    if !bib_style_set {
                        st.bib_style_changed = true;
                        let mut arguments = vec![Value::String(doc_id)];
                        arguments.extend(bib.layout.style_arguments());
                        tx.prefs.bibliography_style_has_been_set = true;
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Document.setBibliographyStyle".to_owned(),
                            arguments,
                        });
                    }
                }
                UpdateStage::BiblsSetText => {
                    let bi = st.live_bibl_indices[st.bibl_rev_pos - 1];
                    let fid = st.fields[bi].wire.id.clone();
                    let (text, bib_is_rich) = if let Some(ref bib) = st.bibliography {
                        if output_format == "rtf" {
                            let entries: Vec<String> = bib
                                .all
                                .iter()
                                .filter(|e| !e.omitted)
                                .map(|e| runs_to_rtf(&e.runs))
                                .collect();
                            if entries.is_empty() {
                                ("{Bibliography}".to_owned(), false)
                            } else {
                                (format!("{{\\rtf {}}}", entries.join("\\par ")), true)
                            }
                        } else {
                            let html: String = bib
                                .all
                                .iter()
                                .filter(|e| !e.omitted)
                                .map(|e| format!("<div class=\"csl-entry\">{}</div>", runs_to_html(&e.runs)))
                                .collect();
                            if html.is_empty() {
                                ("{Bibliography}".to_owned(), false)
                            } else {
                                (html, true)
                            }
                        }
                    } else {
                        ("{Bibliography}".to_owned(), false)
                    };
                    st.bibl_rev_pos -= 1;
                    st.stage = UpdateStage::BiblsCheckEdit;
                    if !st.keep_list
                        && let Some(ref bib) = st.bibliography
                    {
                        st.pending_doc_copy = Some((
                            doc_id.clone(),
                            doc_copy::DocCopy {
                                entries: bibliography_entries(bib),
                                style_id: tx.prefs.style_id.clone(),
                                locale: tx.prefs.locale.clone(),
                            },
                        ));
                    }
                    if batched {
                        let f = &st.fields[bi];
                        let runs = st.bibliography.as_ref().map(bibliography_runs).unwrap_or_default();
                        let code = st.pending_code.take();
                        let same_text =
                            st.keep_list || norm_text(&runs_to_plain(&runs)) == norm_text(&f.wire.text);
                        if code.is_some() || !same_text {
                            let mut write = json!({
                                "id": fid,
                                "bibliography": true,
                                "expectCode": f.wire.code,
                                "expectText": tx.client.codes_only.then(|| f.wire.text.clone()),
                            });
                            if let Some(code) = code {
                                write["code"] = Value::String(code);
                            }
                            if !same_text {
                                write["text"] = Value::String(text);
                                write["isRich"] = Value::Bool(bib_is_rich);
                                write["runs"] = serde_json::to_value(&runs).unwrap_or(Value::Null);
                                // Single-range bibliography edit when we have a matching copy for this style/locale.
                                if !st.bib_style_changed
                                    && !st.force_bibliography
                                    && st.mode == UpdateMode::Normal
                                    && let Some(ref bib) = st.bibliography
                                {
                                    let new_entries = bibliography_entries(bib);
                                    let prev_copy = doc_copies.get(&doc_id).filter(|c| {
                                        c.style_id == tx.prefs.style_id && c.locale == tx.prefs.locale
                                    });
                                    if let Some(prev) = prev_copy
                                        && !prev.entries.is_empty()
                                        && !new_entries.is_empty()
                                        && doc_copy::matches_text(&prev.entries, &f.wire.text)
                                        && let Some(change) =
                                            doc_copy::bibliography_change(&prev.entries, &new_entries)
                                        && change.removed < prev.entries.len()
                                        && !entries_have_line_break(&prev.entries)
                                        && !entries_have_line_break(change.inserted)
                                    {
                                        let inserted: Vec<Value> = change
                                            .inserted
                                            .iter()
                                            .map(|e| serde_json::to_value(&e.runs).unwrap_or(Value::Null))
                                            .collect();
                                        write["bibEdit"] = json!({
                                            "start": change.start,
                                            "removed": change.removed,
                                            "total": prev.entries.len(),
                                            "entries": inserted,
                                        });
                                    }
                                }
                            }
                            st.batch.push(write);
                        }
                        continue;
                    }
                    if st.keep_list {
                        continue;
                    }
                    tx.last_command_sent_ms = now_ms;
                    return StepOutput::ClientCommand(ClientCommand {
                        command: "Field.setText".to_owned(),
                        arguments: vec![
                            Value::String(doc_id),
                            Value::String(fid),
                            Value::String(text),
                            Value::Bool(bib_is_rich),
                        ],
                    });
                }
                UpdateStage::RemoveCodes => {
                    if let Some(idx) = st.remove_list.pop() {
                        let fid = st.fields[idx].wire.id.clone();
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Field.removeCode".to_owned(),
                            arguments: vec![Value::String(doc_id), Value::String(fid)],
                        });
                    }
                    st.stage = UpdateStage::Deletes;
                }
                UpdateStage::Deletes => {
                    if let Some(idx) = st.delete_list.pop() {
                        let fid = st.fields[idx].wire.id.clone();
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Field.delete".to_owned(),
                            arguments: vec![Value::String(doc_id), Value::String(fid)],
                        });
                    }
                    st.stage = UpdateStage::Done;
                }
                UpdateStage::Done => {
                    if !st.batch.is_empty() {
                        let writes = std::mem::take(&mut st.batch);
                        st.awaiting_batch_write = true;
                        tx.last_command_sent_ms = now_ms;
                        return StepOutput::ClientCommand(ClientCommand {
                            command: "Document.writeFields".to_owned(),
                            arguments: vec![Value::String(doc_id), Value::Array(writes)],
                        });
                    }
                    if let Some((id, copy)) = st.pending_doc_copy.take() {
                        doc_copies.insert(id, copy);
                    }
                    st.awaiting_batch_write = false;
                    tx.update_state = None;
                    return self.finish_update_return(db, fmt, ui, now_ms);
                }
            }
        }
    }

    fn finish_update_return(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        ui: Option<&mut dyn IntegrationUi>,
        now_ms: i64,
    ) -> StepOutput {
        let ret = self.tx.as_ref().unwrap().update_return;
        match ret {
            UpdateReturnTarget::SaveAndFinish => self.save_and_finish(now_ms),
            UpdateReturnTarget::BibEditor { .. } => {
                self.open_bibliography_editor(db, fmt, ui, now_ms)
            }
        }
    }

    fn open_bibliography_editor(
        &mut self,
        _db: &dyn SqlBackend,
        _fmt: &dyn IntegrationFormatter,
        _ui: Option<&mut dyn IntegrationUi>,
        now_ms: i64,
    ) -> StepOutput {
        // The update just rewrote the document: read the fields again so the editor sees the final codes.
        let tx = self.tx.as_mut().unwrap();
        let doc_id = tx.info.document_id.clone();
        let ft = if tx.prefs.field_type.is_empty() {
            "Field".to_owned()
        } else {
            tx.prefs.field_type.clone()
        };
        tx.pending_after = AfterAction::BibEditorAfterFields;
        tx.last_command_sent_ms = now_ms;
        StepOutput::ClientCommand(ClientCommand {
            command: "Document.getFields".to_owned(),
            arguments: vec![Value::String(doc_id), Value::String(ft)],
        })
    }

    /// The bibliography editor answered: write the new exclusions, custom texts and uncited items into
    /// the bibliography field, then format the document again.
    fn apply_bibliography_choice(
        &mut self,
        db: &dyn SqlBackend,
        choice: Option<BibliographyChoice>,
        now_ms: i64,
    ) -> StepOutput {
        let Some(ch) = choice else {
            return self.save_and_finish(now_ms);
        };
        let lib = IntegrationLibrary::new(db);
        let uri_of = |key: &str| -> Option<String> {
            lib.get(db, key)
                .ok()
                .flatten()
                .map(|_| item_uri(&lib.uri_base, key))
        };
        let mut next = BibliographyData::default();
        for k in &ch.uncited {
            if !self.bib_editor_cited.contains(k)
                && let Some(u) = uri_of(k.as_str())
            {
                next.uncited.push(json!([u]));
            }
        }
        for k in &ch.omitted {
            if let Some(u) = uri_of(k.as_str()) {
                next.omitted.push(json!([u]));
            }
        }
        for (k, text) in &ch.custom {
            if text.is_empty() {
                continue;
            }
            if let Some(u) = uri_of(k.as_str()) {
                next.custom
                    .push(json!([[u], runs_to_rtf(&rich_to_runs(text))]));
            }
        }
        let fid = self.bib_editor_field_id.clone();
        let code = build_bibl_code(&next).replacen(FIELD_PREFIX, "", 1);
        let tx = self.tx.as_mut().unwrap();
        let doc_id = tx.info.document_id.clone();
        tx.pending_after = AfterAction::BibEditorAfterUpdate { bf_id: fid.clone() };
        tx.last_command_sent_ms = now_ms;
        StepOutput::ClientCommand(ClientCommand {
            command: "Field.setCode".to_owned(),
            arguments: vec![Value::String(doc_id), Value::String(fid), Value::String(code)],
        })
    }

    fn save_and_finish(&mut self, now_ms: i64) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        if !tx.prefs.field_type.is_empty() {
            let xml = build_prefs_xml(&tx.prefs, None);
            let doc_id = tx.info.document_id.clone();
            tx.pending_after = AfterAction::WaitAlertThenFinish;
            tx.last_command_sent_ms = now_ms;
            return StepOutput::ClientCommand(ClientCommand {
                command: "Document.setDocumentData".to_owned(),
                arguments: vec![Value::String(doc_id), Value::String(xml)],
            });
        }
        self.finish_cleanup_step(now_ms)
    }

    fn drain_queue_or_save(&mut self, now_ms: i64) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        if !tx.queue.is_empty() {
            let (cmd, next_after) = tx.queue.remove(0);
            tx.pending_after = next_after;
            tx.last_command_sent_ms = now_ms;
            return StepOutput::ClientCommand(cmd);
        }
        self.save_and_finish(now_ms)
    }

    fn trigger_alert_or_finish(&mut self, msg: String, now_ms: i64) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        tx.queue.clear();
        tx.update_state = None;
        if tx.opened {
            let doc_id = tx.info.document_id.clone();
            tx.pending_after = AfterAction::WaitAlertThenFinish;
            tx.last_command_sent_ms = now_ms;
            return StepOutput::ClientCommand(ClientCommand {
                command: "Document.displayAlert".to_owned(),
                arguments: vec![
                    Value::String(doc_id),
                    Value::String(msg),
                    Value::from(ICON_STOP),
                    Value::from(BTN_OK),
                ],
            });
        }
        self.finish_cleanup_step(now_ms)
    }

    fn finish_cleanup_step(&mut self, now_ms: i64) -> StepOutput {
        let tx = self.tx.as_mut().unwrap();
        if tx.opened {
            if !tx.abandoned {
                tx.abandoned = true;
                let doc_id = tx.info.document_id.clone();
                tx.queue.push((
                    ClientCommand {
                        command: "Document.activate".to_owned(),
                        arguments: vec![Value::String(doc_id.clone())],
                    },
                    AfterAction::WaitAlertThenFinish,
                ));
                tx.pending_after = AfterAction::Finish;
                tx.last_command_sent_ms = now_ms;
                return StepOutput::ClientCommand(ClientCommand {
                    command: "Document.cleanup".to_owned(),
                    arguments: vec![Value::String(doc_id)],
                });
            }
            if !tx.queue.is_empty() {
                let (cmd, next_after) = tx.queue.remove(0);
                tx.pending_after = next_after;
                tx.last_command_sent_ms = now_ms;
                return StepOutput::ClientCommand(cmd);
            }
        }
        let doc_id = if tx.opened {
            tx.info.document_id.clone()
        } else {
            String::new()
        };
        self.tx = None;
        self.pending_dialog = None;
        StepOutput::ClientCommand(ClientCommand {
            command: "Document.complete".to_owned(),
            arguments: vec![Value::String(doc_id)],
        })
    }

    fn resume_after_dialog(
        &mut self,
        db: &dyn SqlBackend,
        fmt: &dyn IntegrationFormatter,
        kind: DialogKind,
        result: Option<Value>,
        now_ms: i64,
    ) -> Option<ClientCommand> {
        let step = match kind {
            DialogKind::DocPrefs => {
                let choice: Option<DocPrefsChoice> =
                    result.and_then(|v| serde_json::from_value(v).ok());
                self.apply_doc_prefs_choice(db, fmt, None, choice, now_ms)
            }
            DialogKind::Citation => {
                let choice: Option<CitationChoice> =
                    result.and_then(|v| serde_json::from_value(v).ok());
                self.apply_citation_choice(db, fmt, choice, now_ms)
            }
            DialogKind::Bibliography => {
                let choice: Option<BibliographyChoice> =
                    result.and_then(|v| serde_json::from_value(v).ok());
                self.apply_bibliography_choice(db, choice, now_ms)
            }
        };
        match step {
            StepOutput::ClientCommand(cmd) => {
                if let Some(ref mut tx) = self.tx {
                    tx.wait_kind = WaitKind::Client;
                }
                Some(cmd)
            }
            StepOutput::WaitingForDialog(_) | StepOutput::Completed => None,
        }
    }
}

// -----------------------------------------------------------------------------
// Pure helpers used by the state machine
// -----------------------------------------------------------------------------

fn truthy_number(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty() && s != "0" && s != "false",
        _ => false,
    }
}

fn parse_wire_fields(wires: Vec<WireField>) -> Vec<ParsedField> {
    let mut note_ordinal = 0usize;
    wires
        .into_iter()
        .enumerate()
        .map(|(index, wire)| {
            let parsed = parse_wire_field_code(&wire.code);
            let in_note = wire.note_type.unwrap_or(0) > 0 || wire.note_index.unwrap_or(0) > 0;
            if in_note {
                note_ordinal += 1;
            }
            let note_index = wire.note_index.unwrap_or(if in_note { note_ordinal } else { 0 });
            match parsed {
                Some(ParsedFieldCode::Item(cite)) => ParsedField {
                    wire,
                    index,
                    kind: FieldKind::Item,
                    cite: Some(cite),
                    bibl: None,
                    note_index,
                },
                Some(ParsedFieldCode::Bibl(bibl)) => ParsedField {
                    wire,
                    index,
                    kind: FieldKind::Bibl,
                    cite: None,
                    bibl: Some(bibl),
                    note_index,
                },
                None => ParsedField {
                    wire,
                    index,
                    kind: FieldKind::Other,
                    cite: None,
                    bibl: None,
                    note_index,
                },
            }
        })
        .collect()
}

fn strip_citation_spans(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut pos = 0usize;
    while let Some(rel) = html[pos..].find("<span") {
        let start = pos + rel;
        out.push_str(&html[pos..start]);
        if let Some(gt_rel) = html[start..].find('>') {
            let tag = &html[start..start + gt_rel + 1];
            if tag.contains("class=\"citation\"") && tag.contains("data-citation") {
                let inner_start = start + gt_rel + 1;
                if let Some(close_rel) = html[inner_start..].find("</span>") {
                    out.push_str(&html[inner_start..inner_start + close_rel]);
                    pos = inner_start + close_rel + "</span>".len();
                    continue;
                }
            }
            out.push_str(tag);
            pos = start + gt_rel + 1;
        } else {
            out.push_str(&html[start..]);
            pos = html.len();
            break;
        }
    }
    out.push_str(&html[pos..]);
    out
}

fn build_dialog_items(
    lib: &IntegrationLibrary,
    db: &dyn SqlBackend,
    data: Option<&CitationData>,
) -> Vec<CitationDialogItem> {
    let Some(d) = data else {
        return Vec::new();
    };
    d.citation_items
        .iter()
        .map(|ci| {
            let resolved = lib.resolve(db, ci).ok().flatten();
            let csl = resolved
                .as_ref()
                .map(|r| r.csl.clone())
                .or_else(|| ci.item_data.clone())
                .unwrap_or_default();
            let authors: Vec<String> = ["author", "editor", "container-author"]
                .iter()
                .find_map(|field| csl.get(*field).and_then(Value::as_array).filter(|a| !a.is_empty()))
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| {
                            a.get("family")
                                .or_else(|| a.get("literal"))
                                .or_else(|| a.get("given"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                        })
                        .take(3)
                        .collect()
                })
                .unwrap_or_default();
            let year = csl
                .get("issued")
                .and_then(|issued| {
                    issued
                        .get("date-parts")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(|v| match v {
                            Value::Number(n) => n.as_i64().map(|y| y.to_string()),
                            Value::String(s) => {
                                let t = s.trim();
                                (!t.is_empty()).then(|| t.to_owned())
                            }
                            _ => None,
                        })
                        .or_else(|| {
                            issued
                                .get("raw")
                                .or_else(|| issued.get("literal"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|s| {
                                    s.split(|c: char| !c.is_ascii_digit())
                                        .find(|tok| tok.len() == 4)
                                        .unwrap_or(s)
                                        .to_owned()
                                })
                        })
                })
                .unwrap_or_default();
            CitationDialogItem {
                key: resolved.and_then(|r| r.key),
                title: csl
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                creators: authors.join(", "),
                year,
                locator: ci.locator.clone().unwrap_or_default(),
                label: ci.label.clone().unwrap_or_else(|| "page".to_owned()),
                prefix: ci.prefix.clone().unwrap_or_default(),
                suffix: ci.suffix.clone().unwrap_or_default(),
                suppress_author: ci.suppress_author == Some(true),
                author_only: ci.author_only == Some(true),
            }
        })
        .collect()
}

fn build_citation_data(
    lib: &IntegrationLibrary,
    db: &dyn SqlBackend,
    choice: &CitationChoice,
    old: Option<&CitationData>,
) -> Result<CitationData, String> {
    let mut items = Vec::with_capacity(choice.items.len());
    for c in &choice.items {
        let mut ci: Option<CitationItem> = None;
        if let Some(ref k) = c.key
            && !k.is_empty()
        {
            let d = lib
                .get(db, k)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("The item {k} is not in the library."))?;
            let old_ci = c
                .existing
                .and_then(|idx| old.and_then(|o| o.citation_items.get(idx)));
            let nid = old_ci
                .and_then(|o| o.id.is_number().then(|| o.id.clone()))
                .unwrap_or_else(|| Value::from(numeric_id(k)));
            let mut csl = item_to_csl(&d);
            csl.insert("id".into(), nid.clone());
            // Mirror upstream Zotero (`uriMap.getZoteroItemForURIs`): preserve existing synced
            // URIs from the field and append the local URI only if missing.
            let mut uris = old_ci.map(|o| o.uris.clone()).unwrap_or_default();
            let local = item_uri(&lib.uri_base, k);
            if !uris.contains(&local)
                && !old_ci.is_some_and(|o| keys_of_citation_item(o).contains(k))
            {
                uris.push(local);
            }
            if uris.is_empty() {
                uris.push(item_uri(&lib.uri_base, k));
            }
            ci = Some(CitationItem {
                id: nid,
                uris,
                item_data: Some(csl),
                locator: None,
                label: None,
                prefix: None,
                suffix: None,
                suppress_author: None,
                author_only: None,
                extra: old_ci.map(|o| o.extra.clone()).unwrap_or_default(),
            });
        } else if let Some(idx) = c.existing
            && let Some(old_ci) = old.and_then(|o| o.citation_items.get(idx))
        {
            ci = Some(old_ci.clone());
        }
        let Some(mut ci) = ci else {
            continue;
        };
        ci.locator = None;
        ci.label = None;
        ci.prefix = None;
        ci.suffix = None;
        ci.suppress_author = None;
        ci.author_only = None;
        if let Some(loc) = c.locator.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            ci.locator = Some(loc.to_owned());
            ci.label = Some(
                c.label
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("page")
                    .to_owned(),
            );
        }
        if let Some(pre) = c.prefix.as_deref().filter(|s| !s.is_empty()) {
            ci.prefix = Some(pre.to_owned());
        }
        if let Some(suf) = c.suffix.as_deref().filter(|s| !s.is_empty()) {
            ci.suffix = Some(suf.to_owned());
        }
        if c.suppress_author == Some(true) {
            ci.suppress_author = Some(true);
        }
        if c.author_only == Some(true) {
            ci.author_only = Some(true);
        }
        items.push(ci);
    }
    let mut props = CitationProperties {
        note_index: Some(0),
        ..Default::default()
    };
    if let Some(cust) = old.and_then(|o| o.properties.custom.clone()).filter(|s| !s.is_empty()) {
        props.custom = Some(cust);
    }
    if choice
        .unsorted
        .or_else(|| old.and_then(|o| o.properties.unsorted))
        == Some(true)
    {
        props.unsorted = Some(true);
    }
    Ok(CitationData {
        citation_id: old
            .map(|o| o.citation_id.clone())
            .unwrap_or_else(new_citation_id),
        properties: props,
        citation_items: items,
        schema: Some(CITATION_SCHEMA.to_owned()),
        extra: Map::new(),
    })
}

fn uri_list(v: &Value) -> Vec<String> {
    match v {
        Value::Array(arr) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Value::String(s) => vec![s.clone()],
        _ => Vec::new(),
    }
}

/// Inputs built from wire fields and the library for [`IntegrationFormatter::format_document`],
/// shared by real commands and background session preparation.
pub struct PreparedDocumentInput {
    pub style_info: StyleInfo,
    pub style_id: String,
    pub locale: String,
    pub citations: Vec<DocCitationInput>,
    pub csl_by_id: BTreeMap<String, Map<String, Value>>,
    pub uncited: Vec<String>,
    pub omitted: Vec<String>,
    pub custom: BTreeMap<String, Vec<Run>>,
}

/// Parse document preferences XML and wire fields (`getFields`) and resolve every cited/uncited
/// item from `db` using the same code as a real integration command.
pub fn prepare_document_input(
    db: &dyn SqlBackend,
    fmt: &dyn IntegrationFormatter,
    prefs_xml: &str,
    wires: Vec<WireField>,
) -> CoreResult<Option<PreparedDocumentInput>> {
    let Some(prefs) = parse_prefs_xml(Some(prefs_xml)) else {
        return Ok(None);
    };
    let style_id = style_url_to_id(&prefs.style_id);
    if style_id.is_empty() {
        return Ok(None);
    }
    let fields = parse_wire_fields(wires);
    let active_indices: Vec<usize> = fields
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (f.kind == FieldKind::Item && f.cite.is_some()).then_some(i))
        .collect();
    let bd = fields
        .iter()
        .find(|f| f.kind == FieldKind::Bibl)
        .and_then(|f| f.bibl.as_ref());
    let lib = IntegrationLibrary::new(db);
    build_format_input(
        db,
        fmt,
        &lib,
        &style_id,
        &prefs.locale,
        &fields,
        &active_indices,
        bd,
    )
    .map(Some)
}

#[allow(clippy::too_many_arguments)]
fn build_format_input(
    db: &dyn SqlBackend,
    fmt: &dyn IntegrationFormatter,
    lib: &IntegrationLibrary,
    style_id: &str,
    locale: &str,
    fields: &[ParsedField],
    active_indices: &[usize],
    bd: Option<&BibliographyData>,
) -> CoreResult<PreparedDocumentInput> {
    let style_info = fmt.resolve_style(style_id)?;
    let is_note = style_info.xclass == "note";

    // Prefetch all referenced library item keys in one batched `IN (...)` query so neither
    // `prepare_and_format` nor `UpdateStage::ItemsSetText` triggers N+1 SQLite queries.
    let mut all_keys: Vec<String> = Vec::with_capacity(active_indices.len());
    for &fi in active_indices {
        if let Some(ref cite) = fields[fi].cite {
            for ci in &cite.citation_items {
                all_keys.extend(keys_of_citation_item(ci));
            }
        }
    }
    if let Some(b) = bd {
        for u in b.uncited.iter().chain(b.omitted.iter()) {
            for uri in uri_list(u) {
                if let Some(k) = uri_to_key(&uri) {
                    all_keys.push(k);
                }
            }
        }
        for c in &b.custom {
            if let Some(arr) = c.as_array()
                && let Some(first) = arr.first()
            {
                for uri in uri_list(first) {
                    if let Some(k) = uri_to_key(&uri) {
                        all_keys.push(k);
                    }
                }
            }
        }
    }
    lib.prefetch_keys(db, all_keys)?;

    let mut csl_by_id: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut doc_citations: Vec<DocCitationInput> = Vec::with_capacity(active_indices.len());

    for &fi in active_indices {
        let f = &fields[fi];
        let cite = f.cite.as_ref().unwrap();
        let mut dc_items = Vec::with_capacity(cite.citation_items.len());
        for ci in &cite.citation_items {
            if let Some(r) = lib.resolve(db, ci)? {
                csl_by_id.insert(r.csl_id.clone(), r.csl);
                dc_items.push(DocCitationItemInput {
                    id: r.csl_id,
                    locator: ci.locator.clone(),
                    label: ci
                        .locator
                        .as_ref()
                        .map(|_| ci.label.clone().unwrap_or_else(|| "page".to_owned())),
                    prefix: ci.prefix.clone(),
                    suffix: ci.suffix.clone(),
                    suppress_author: ci.suppress_author,
                    author_only: ci.author_only,
                });
            }
        }
        doc_citations.push(DocCitationInput {
            citation_id: format!("{}~{}", cite.citation_id, f.index),
            note_index: if is_note {
                if f.note_index != 0 {
                    f.note_index
                } else {
                    f.index + 1
                }
            } else {
                0
            },
            items: dc_items,
            unsorted: cite.properties.unsorted == Some(true),
        });
    }

    let mut id_of = |uris: Vec<String>| -> Option<String> {
        let ci = CitationItem {
            id: Value::String(String::new()),
            uris,
            item_data: None,
            locator: None,
            label: None,
            prefix: None,
            suffix: None,
            suppress_author: None,
            author_only: None,
            extra: Map::new(),
        };
        let r = lib.resolve(db, &ci).ok().flatten()?;
        csl_by_id.insert(r.csl_id.clone(), r.csl);
        Some(r.csl_id)
    };

    let uncited: Vec<String> = bd
        .map(|b| {
            b.uncited
                .iter()
                .filter_map(|u| id_of(uri_list(u)))
                .collect()
        })
        .unwrap_or_default();
    let omitted: Vec<String> = bd
        .map(|b| {
            b.omitted
                .iter()
                .filter_map(|u| id_of(uri_list(u)))
                .collect()
        })
        .unwrap_or_default();
    let mut custom: BTreeMap<String, Vec<Run>> = BTreeMap::new();
    if let Some(b) = bd {
        for c in &b.custom {
            if let Some(arr) = c.as_array()
                && arr.len() >= 2
                && let Some(text) = arr[1].as_str()
                && let Some(id) = id_of(uri_list(&arr[0]))
            {
                custom.insert(id, rich_to_runs(text));
            }
        }
    }

    Ok(PreparedDocumentInput {
        style_info,
        style_id: style_id.to_owned(),
        locale: locale.to_owned(),
        citations: doc_citations,
        csl_by_id,
        uncited,
        omitted,
        custom,
    })
}

#[allow(clippy::too_many_arguments)]
fn prepare_and_format(
    db: &dyn SqlBackend,
    fmt: &dyn IntegrationFormatter,
    lib: &IntegrationLibrary,
    doc_id: &str,
    style_id: &str,
    locale: &str,
    fields: &[ParsedField],
    active_indices: &[usize],
    bd: Option<&BibliographyData>,
) -> CoreResult<(StyleInfo, Vec<DocCitationInput>, FormatDocumentOutput)> {
    let input = build_format_input(db, fmt, lib, style_id, locale, fields, active_indices, bd)?;
    let out = fmt.format_document(
        doc_id,
        &input.style_id,
        &input.locale,
        &input.citations,
        &input.csl_by_id,
        &input.uncited,
        &input.omitted,
        &input.custom,
    )?;
    Ok((input.style_info, input.citations, out))
}

// -----------------------------------------------------------------------------
// HTTP route adapter
// -----------------------------------------------------------------------------

fn parse_double_encoded_json(req: &ApiRequest) -> Value {
    let raw = req
        .body
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
        if let Value::String(inner) = &v
            && let Ok(v2) = serde_json::from_str::<Value>(inner)
        {
            return v2;
        }
        return v;
    }
    Value::String(raw)
}

/// Handle `/connector/document/execCommand`, `/connector/document/respond`,
/// and `/zotero-next/integration/dialogs*`. Returns `None` for other paths.
pub fn handle_integration_request(
    state: &mut IntegrationState,
    db: &dyn SqlBackend,
    fmt: &dyn IntegrationFormatter,
    ui: Option<&mut dyn IntegrationUi>,
    req: &ApiRequest,
    now_ms: i64,
) -> Option<ApiResponse> {
    let method = req.method.to_ascii_uppercase();
    if method == "POST" && req.path == "/connector/document/execCommand" {
        let body = parse_double_encoded_json(req);
        let Some(cmd) = body.get("command").and_then(Value::as_str) else {
            return Some(text_response(400, "text/plain", "Invalid request"));
        };
        return Some(match state.exec_command(cmd, now_ms) {
            Ok(mut c) => {
                if let Some(abilities) = body.get("zincAbilities") {
                    let picked = body
                        .get("citation")
                        .and_then(|v| serde_json::from_value(v.clone()).ok());
                    c.arguments.push(state.extend_command(abilities, picked));
                }
                json_response(200, &c.to_json())
            }
            Err((status, msg)) => text_response(status, "text/plain", msg),
        });
    }

    if method == "POST" && req.path == "/connector/document/respond" {
        let body = parse_double_encoded_json(req);
        return Some(match state.respond(db, fmt, ui, body, now_ms) {
            Ok(StepOutput::ClientCommand(c)) => json_response(200, &c.to_json()),
            Ok(StepOutput::WaitingForDialog(d)) => json_response(202, &json!({ "waitingForDialog": d.id })),
            Ok(StepOutput::Completed) => json_response(200, &json!({ "command": "Document.complete", "arguments": [""] })),
            Err((status, msg)) => text_response(status, "text/plain", msg),
        });
    }

    if method == "GET" && req.path == "/zotero-next/integration/dialogs" {
        return Some(json_response(200, &state.poll_dialogs(now_ms)));
    }

    if method == "POST"
        && let Some(id) = req.path.strip_prefix("/zotero-next/integration/dialogs/")
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        let body = parse_double_encoded_json(req);
        let secret = header(req, "x-zinc-dialog-secret")
            .or_else(|| body.get("secret").and_then(Value::as_str))
            .unwrap_or("");
        let result = body.get("result").cloned().filter(|v| !v.is_null());
        return Some(match state.answer_dialog(db, fmt, id, secret, result, now_ms) {
            Ok(_) => json_response(200, &json!({ "ok": true })),
            Err((status, val)) => json_response(status, &val),
        });
    }

    None
}

// -----------------------------------------------------------------------------
// Tests
// -----------------------------------------------------------------------------

pub mod doc_copy;

#[cfg(test)]
mod docfields_parity_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use zn_db::db::items::{create_item, CreateItemOptions};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    #[test]
    fn wire_fields_from_google_docs_have_an_empty_note_index_outside_footnotes() {
        let note_index = |v: Value| {
            let f = json!([{ "id": "abc123", "text": "{Updating}", "code": "TEMP", "noteIndex": v, "adjacent": false }]);
            serde_json::from_value::<Vec<WireField>>(f).expect("fields are read")[0].note_index
        };
        assert_eq!(note_index(json!("")), None);
        assert_eq!(note_index(Value::Null), None);
        assert_eq!(note_index(json!(0)), Some(0));
        assert_eq!(note_index(json!(3)), Some(3));
    }

    #[test]
    fn field_codes_with_words_trailing_mergeformat_switch_are_read() {
        let item = r#" ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"z1","properties":{"noteIndex":0},"citationItems":[{"id":77}]} \* MERGEFORMAT "#;
        assert!(matches!(parse_field_code(item), Some(ParsedFieldCode::Item(_))));
        let bibl = r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY \* MERGEFORMAT "#;
        assert!(matches!(parse_field_code(bibl), Some(ParsedFieldCode::Bibl(_))));
        // a backslash inside the JSON is not a switch
        let inner = r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"z2","properties":{"noteIndex":0,"plainCitation":"see \\* here"},"citationItems":[{"id":1}]}"#;
        assert!(matches!(parse_field_code(inner), Some(ParsedFieldCode::Item(_))));
        assert!(parse_field_code(r"ADDIN ZOTERO_ITEM CSL_CITATION {not json \* MERGEFORMAT").is_none());
    }

    #[derive(Default)]
    struct MockFormatter;
    impl IntegrationFormatter for MockFormatter {
        fn quick_copy_settings(&self, _db: &dyn SqlBackend) -> (String, String) {
            ("vancouver".to_owned(), "en-US".to_owned())
        }
        fn resolve_style(&self, style_id: &str) -> CoreResult<StyleInfo> {
            Ok(StyleInfo {
                xml: "<style class=\"in-text\"><bibliography/></style>".to_owned(),
                default_locale: Some("en-US".to_owned()),
                xclass: "in-text".to_owned(),
                title: style_id.to_owned(),
                has_bibliography: true,
            })
        }
        fn format_document(
            &self,
            _doc_id: &str,
            style_id: &str,
            _locale: &str,
            citations: &[DocCitationInput],
            csl_by_id: &BTreeMap<String, Map<String, Value>>,
            uncited: &[String],
            omitted: &[String],
            _custom: &BTreeMap<String, Vec<Run>>,
        ) -> CoreResult<FormatDocumentOutput> {
            let mut map = BTreeMap::new();
            let mut order: Vec<String> = Vec::new();
            for c in citations {
                let mut nums = Vec::new();
                for it in &c.items {
                    let pos = if let Some(p) = order.iter().position(|x| x == &it.id) {
                        p + 1
                    } else {
                        order.push(it.id.clone());
                        order.len()
                    };
                    nums.push(pos.to_string());
                }
                let text = if style_id == "apa" {
                    "(Smith & Jones, 2020)".to_owned()
                } else {
                    format!("({})", nums.join(","))
                };
                map.insert(
                    c.citation_id.clone(),
                    vec![Run {
                        t: text,
                        ..Default::default()
                    }],
                );
            }
            for id in uncited {
                if !order.iter().any(|x| x == id) {
                    order.push(id.clone());
                }
            }
            let bib_entries = order
                .into_iter()
                .map(|id| {
                    let is_omitted = omitted.iter().any(|o| o == &id);
                    let title = csl_by_id
                        .get(&id)
                        .and_then(|c| c.get("title"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let runs = vec![Run {
                        t: title,
                        ..Default::default()
                    }];
                    FormattedBibEntry {
                        ids: vec![id],
                        runs: runs.clone(),
                        default_runs: runs,
                        omitted: is_omitted,
                        custom: false,
                    }
                })
                .collect();
            Ok(FormatDocumentOutput {
                citations: map,
                bibliography: Some(FormattedBibliography {
                    all: bib_entries,
                    layout: BibliographyLayout::default(),
                }),
            })
        }
        fn format_single(
            &self,
            _style_id: &str,
            _locale: &str,
            _citation: &DocCitationInput,
            _csl_by_id: &BTreeMap<String, Map<String, Value>>,
        ) -> CoreResult<Vec<Run>> {
            Ok(vec![Run {
                t: "(1)".to_owned(),
                ..Default::default()
            }])
        }
    }

    struct ScriptedUi {
        doc_prefs_q: Vec<Option<DocPrefsChoice>>,
        citation_q: Vec<Option<CitationChoice>>,
    }
    impl IntegrationUi for ScriptedUi {
        fn citation(&mut self, _req: &CitationDialog) -> Option<CitationChoice> {
            self.citation_q.remove(0)
        }
        fn bibliography(&mut self, _req: &BibliographyDialog) -> Option<BibliographyChoice> {
            None
        }
        fn doc_prefs(&mut self, _req: &DocPrefsDialog) -> Option<DocPrefsChoice> {
            self.doc_prefs_q.remove(0)
        }
    }

    struct FakeWord {
        fields: Vec<WireField>,
        doc_data: String,
        cursor: Option<String>,
        n: usize,
        alerts: Vec<String>,
        alert_answer: i64,
        log: Vec<String>,
        set_text_ids: Vec<String>,
        /// Where `Document.insertField` puts the next field (else at the end).
        insert_at: Option<usize>,
        /// The ids asked for with `Document.getFieldTexts`, and the writes of `Document.writeFields`.
        texts_asked: Vec<String>,
        writes: Vec<Value>,
        output_format: String,
    }
    impl FakeWord {
        fn new() -> Self {
            Self {
                fields: Vec::new(),
                doc_data: String::new(),
                cursor: None,
                n: 0,
                alerts: Vec::new(),
                alert_answer: 1,
                log: Vec::new(),
                set_text_ids: Vec::new(),
                insert_at: None,
                texts_asked: Vec::new(),
                writes: Vec::new(),
                output_format: "html".to_owned(),
            }
        }
        fn handle(&mut self, cmd: &str, args: &[Value]) -> Value {
            self.log.push(cmd.to_owned());
            match cmd {
                "Application.getActiveDocument" => json!({
                    "documentID": "doc1",
                    "outputFormat": self.output_format,
                    "supportedNotes": ["footnotes", "endnotes"],
                    "supportsTextInsertion": true,
                    "supportsCitationMerging": true,
                    "processorName": "Test Word"
                }),
                "Document.getDocumentData" => Value::String(self.doc_data.clone()),
                "Document.setDocumentData" => {
                    self.doc_data = args[1].as_str().unwrap_or("").to_owned();
                    Value::Null
                }
                "Document.canInsertField" => Value::Bool(true),
                "Document.cursorInField" => self
                    .cursor
                    .as_ref()
                    .and_then(|c| self.fields.iter().find(|f| &f.id == c))
                    .map(|f| serde_json::to_value(f).unwrap())
                    .unwrap_or(Value::Null),
                "Document.insertField" => {
                    self.n += 1;
                    let f = WireField {
                        id: format!("f{}", self.n),
                        code: "TEMP".to_owned(),
                        text: "{Updating}".to_owned(),
                        note_index: None,
                        note_type: args.get(2).and_then(Value::as_i64),
                        adjacent: Some(Value::Bool(false)),
                    };
                    self.cursor = Some(f.id.clone());
                    let at = self.insert_at.take().unwrap_or(self.fields.len());
                    self.fields.insert(at, f.clone());
                    serde_json::to_value(f).unwrap()
                }
                "Document.getFields" => {
                    let mut fields = self.fields.clone();
                    if args.get(2).and_then(Value::as_str) == Some("codesOnly") {
                        fields.iter_mut().for_each(|f| f.text.clear());
                    }
                    serde_json::to_value(fields).unwrap()
                }
                "Document.getFieldTexts" => {
                    let mut texts = Map::new();
                    for id in args[1].as_array().unwrap() {
                        let id = id.as_str().unwrap();
                        let f = self.fields.iter().find(|f| f.id == id).unwrap();
                        self.texts_asked.push(id.to_owned());
                        texts.insert(id.to_owned(), Value::String(f.text.clone()));
                    }
                    Value::Object(texts)
                }
                "Document.writeFields" => {
                    for write in args[1].as_array().unwrap() {
                        let f = self.fields.iter_mut().find(|f| write["id"] == f.id.as_str()).unwrap();
                        assert_eq!(write["expectCode"], f.code.as_str());
                        if !write["expectText"].is_null() {
                            assert_eq!(write["expectText"], f.text.as_str());
                        }
                        if let Some(code) = write["code"].as_str() {
                            f.code = code.to_owned();
                        }
                        if !write["runs"].is_null() {
                            let runs: Vec<Run> = serde_json::from_value(write["runs"].clone()).unwrap();
                            f.text = runs_to_plain(&runs);
                        }
                        self.writes.push(write.clone());
                    }
                    Value::Null
                }
                "Document.setBibliographyStyle"
                | "Field.select"
                | "Document.activate"
                | "Document.cleanup" => Value::Null,
                "Document.displayAlert" => {
                    self.alerts
                        .push(args[1].as_str().unwrap_or("").to_owned());
                    Value::from(self.alert_answer)
                }
                "Field.setCode" => {
                    let id = args[1].as_str().unwrap();
                    let code = args[2].as_str().unwrap().to_owned();
                    self.fields.iter_mut().find(|f| f.id == id).unwrap().code = code;
                    Value::Null
                }
                "Field.setText" => {
                    let id = args[1].as_str().unwrap();
                    let html = args[2].as_str().unwrap();
                    let plain = runs_to_plain(&html_to_runs(html));
                    self.set_text_ids.push(id.to_owned());
                    self.fields.iter_mut().find(|f| f.id == id).unwrap().text = plain;
                    Value::Null
                }
                "Field.delete" | "Field.removeCode" => {
                    let id = args[1].as_str().unwrap();
                    self.fields.retain(|f| f.id != id);
                    if self.cursor.as_deref() == Some(id) {
                        self.cursor = None;
                    }
                    Value::Null
                }
                _ => Value::Null,
            }
        }

        fn run(
            &mut self,
            state: &mut IntegrationState,
            db: &dyn SqlBackend,
            fmt: &dyn IntegrationFormatter,
            ui: Option<&mut dyn IntegrationUi>,
            command: &str,
        ) {
            let cmd = state.exec_command(command, 1000).unwrap();
            self.drive(state, db, fmt, ui, cmd);
        }

        /// `addCitation` as a client with every ability sends it: the item already picked, so no dialog.
        fn add_picked(&mut self, state: &mut IntegrationState, db: &dyn SqlBackend, key: &str) {
            let cmd = state.exec_command("addCitation", 1000).unwrap();
            let picked = CitationChoice {
                items: vec![CitationChoiceItem {
                    key: Some(key.into()),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let honoured = state.extend_command(&json!(["codesOnly", "batchWrite", "pickedItem"]), Some(picked));
            assert_eq!(honoured, json!({ "zincAbilities": ["codesOnly", "batchWrite", "pickedItem"] }));
            self.drive(state, db, &MockFormatter, None, cmd);
        }

        fn drive(
            &mut self,
            state: &mut IntegrationState,
            db: &dyn SqlBackend,
            fmt: &dyn IntegrationFormatter,
            mut ui: Option<&mut dyn IntegrationUi>,
            mut cmd: ClientCommand,
        ) {
            loop {
                if cmd.command == "Document.complete" {
                    break;
                }
                let ans = self.handle(&cmd.command, &cmd.arguments);
                let ui_ref: Option<&mut dyn IntegrationUi> = match ui {
                    Some(ref mut u) => Some(&mut **u),
                    None => None,
                };
                match state
                    .respond(db, fmt, ui_ref, ans, 1000)
                    .unwrap()
                {
                    StepOutput::ClientCommand(next) => cmd = next,
                    StepOutput::WaitingForDialog(_) | StepOutput::Completed => break,
                }
            }
        }
    }

    #[test]
    fn field_code_prefs_and_runs_roundtrip() {
        let p = default_prefs("vancouver", "en-US");
        let xml = build_prefs_xml(&p, None);
        let back = parse_prefs_xml(Some(&xml)).unwrap();
        assert_eq!(back.style_id, "http://www.zotero.org/styles/vancouver");
        assert_eq!(back.locale, "en-US");
        assert_eq!(back.field_type, "Field");

        let runs = html_to_runs("<i>italic</i> <b>bold</b> <sup>1</sup>");
        let rtf = runs_to_rtf(&runs);
        assert_eq!(rtf_to_plain(&rtf), "italic bold 1");
        assert_eq!(
            runs_to_html(&runs),
            "<i>italic</i> <b>bold</b> <sup>1</sup>"
        );
        assert_eq!(
            uri_to_key("http://zotero.org/users/local/znlocal0/items/AAAAAAA1").as_deref(),
            Some("AAAAAAA1")
        );
    }

    #[test]
    fn word_integration_insert_refresh_and_merge_adjacent() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Deep learning for radiology" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("AAAAAAA1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        create_item(
            &db,
            json!({ "itemType": "book", "title": "Surgical anatomy" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("BBBBBBB2".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let mut state = IntegrationState::new();
        let fmt = MockFormatter;
        let mut word = FakeWord::new();
        let mut ui = ScriptedUi {
            doc_prefs_q: vec![Some(DocPrefsChoice {
                style: "vancouver".into(),
                locale: Some("en-US".into()),
                note_type: Some(1),
                field_type: Some("Field".into()),
                ..Default::default()
            })],
            citation_q: vec![
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("AAAAAAA1".into()),
                        locator: Some("12".into()),
                        label: Some("page".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("BBBBBBB2".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
            ],
        };

        word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditCitation");
        assert_eq!(word.fields.len(), 1);
        assert_eq!(word.fields[0].text, "(1)");
        assert_eq!(word.log[0], "Application.getActiveDocument");
        assert_eq!(word.log[1], "Document.getDocumentData");

        word.cursor = None;
        word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditCitation");
        assert_eq!(word.fields.len(), 2);
        assert_eq!(word.fields[1].text, "(2)");

        // Merge adjacent on refresh
        word.fields[0].adjacent = Some(Value::Bool(true));
        word.run(&mut state, &db, &fmt, Some(&mut ui), "refresh");
        assert_eq!(word.fields.len(), 1);
        assert_eq!(word.fields[0].text, "(1,2)");

        // Unlink citations
        word.alert_answer = 1;
        word.run(&mut state, &db, &fmt, Some(&mut ui), "removeCodes");
        assert!(word.fields.is_empty());
    }

    #[test]
    fn a_citation_in_all_caps_text_is_not_hand_edited() {
        let props = CitationProperties {
            plain_citation: Some("(Straße et al., 2016a)".to_owned()),
            ..Default::default()
        };
        for same in ["(Straße et al., 2016a)", "(STRASSE ET AL., 2016A)", "(STRAßE ET AL., 2016A)"] {
            assert!(!is_hand_edited(&props, same), "{same}");
        }
        for edited in ["(STRASSE, 2016A)", "(straße et al., 2016a)", "(Straße ET AL., 2016a)", ""] {
            assert!(is_hand_edited(&props, edited), "{edited}");
        }
    }

    /// Zotero updates with ignoreCitationChanges = false after adding a citation or a bibliography: a citation the user
    /// typed into is asked about, never silently overwritten. The citation just added is never asked about.
    #[test]
    fn a_hand_edited_citation_elsewhere_is_asked_about_when_something_is_added() {
        const EDITED: &str = "(1, see also my notes)";
        for command in ["addCitation", "addBibliography"] {
            for (answer, kept) in [(1, true), (0, false)] {
                let db = RusqliteBackend::open_library(":memory:").unwrap();
                for (key, title) in [("AAAAAAA1", "First work"), ("BBBBBBB2", "Second work")] {
                    create_item(
                        &db,
                        json!({ "itemType": "book", "title": title }).as_object().unwrap(),
                        None,
                        CreateItemOptions {
                            key: Some(key.into()),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                }
                let pick = |key: &str| {
                    Some(CitationChoice {
                        items: vec![CitationChoiceItem {
                            key: Some(key.into()),
                            ..Default::default()
                        }],
                        ..Default::default()
                    })
                };
                let mut ui = ScriptedUi {
                    doc_prefs_q: vec![Some(DocPrefsChoice {
                        style: "vancouver".into(),
                        locale: Some("en-US".into()),
                        note_type: Some(1),
                        field_type: Some("Field".into()),
                        ..Default::default()
                    })],
                    citation_q: vec![pick("AAAAAAA1"), pick("BBBBBBB2")],
                };
                let mut state = IntegrationState::new();
                let mut word = FakeWord::new();
                word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
                assert!(word.alerts.is_empty(), "{:?}", word.alerts);

                word.fields[0].text = EDITED.to_owned();
                word.cursor = None;
                word.alert_answer = answer;
                word.run(&mut state, &db, &MockFormatter, Some(&mut ui), command);

                assert_eq!(word.alerts.len(), 1, "{command}: {:?}", word.alerts);
                assert!(word.alerts[0].contains(EDITED), "{command}: {:?}", word.alerts);
                assert_eq!(word.fields[0].text == EDITED, kept, "{command}, answer {answer}");
                assert_eq!(word.fields[0].code.contains("\"dontUpdate\":true"), kept, "{command}");
            }
        }
    }

    /// A code that only orders its JSON differently (another plugin wrote it) is left alone; one whose item data differs
    /// from the library is still written.
    #[test]
    fn a_code_in_another_key_order_is_not_written_again() {
        fn reversed(v: &Value) -> Value {
            match v {
                Value::Object(m) => Value::Object(m.iter().rev().map(|(k, v)| (k.clone(), reversed(v))).collect()),
                Value::Array(a) => Value::Array(a.iter().map(reversed).collect()),
                other => other.clone(),
            }
        }
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({ "itemType": "book", "title": "First work" }).as_object().unwrap(),
            None,
            CreateItemOptions {
                key: Some("AAAAAAA1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let pick = || {
            Some(CitationChoice {
                items: vec![CitationChoiceItem {
                    key: Some("AAAAAAA1".into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
        };
        let mut ui = ScriptedUi {
            doc_prefs_q: vec![Some(DocPrefsChoice {
                style: "vancouver".into(),
                locale: Some("en-US".into()),
                note_type: Some(1),
                field_type: Some("Field".into()),
                ..Default::default()
            })],
            citation_q: vec![pick(), pick(), pick()],
        };
        let mut state = IntegrationState::new();
        let mut word = FakeWord::new();
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");

        // Key-order-only difference is left alone even on Refresh.
        let written = word.fields[0].code.clone();
        let json_at = written.find('{').unwrap();
        let data: Value = serde_json::from_str(&written[json_at..]).unwrap();
        let other_order = format!("{}{}", &written[..json_at], reversed(&data));
        assert_ne!(other_order, written);
        word.fields[0].code.clone_from(&other_order);
        word.cursor = None;
        word.run(&mut state, &db, &MockFormatter, None, "refresh");
        assert_eq!(word.fields[0].code, other_order);

        // On addCitation (FORCE_CITATIONS_FALSE), an untouched citation's stale itemData stays as is.
        word.fields[0].code = other_order.replace("First work", "An older title");
        word.cursor = None;
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
        assert!(word.fields[0].code.contains("An older title"), "{}", word.fields[0].code);

        // On Refresh (FORCE_CITATIONS_REGENERATE), stale itemData is updated from the library.
        word.cursor = None;
        word.run(&mut state, &db, &MockFormatter, None, "refresh");
        assert!(word.fields[0].code.contains("First work"), "{}", word.fields[0].code);
    }

    /// A client that announces the abilities (the Word add-in) ends with the same document as Zotero's own command set
    /// gives, asks for the texts of only the fields it writes, and writes them in one command.
    #[test]
    fn a_client_with_abilities_writes_the_same_document_in_one_batch() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, title) in [("AAAAAAA1", "First work"), ("BBBBBBB2", "Second work"), ("CCCCCCC3", "Third work")] {
            create_item(
                &db,
                json!({ "itemType": "book", "title": title }).as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let pick = |key: &str| {
            Some(CitationChoice {
                items: vec![CitationChoiceItem {
                    key: Some(key.into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
        };
        // two citations and a bibliography, then a third citation between the two
        let built = || {
            let mut state = IntegrationState::new();
            let mut word = FakeWord::new();
            let mut ui = ScriptedUi {
                doc_prefs_q: vec![Some(DocPrefsChoice {
                    style: "vancouver".into(),
                    locale: Some("en-US".into()),
                    note_type: Some(1),
                    field_type: Some("Field".into()),
                    ..Default::default()
                })],
                citation_q: vec![pick("AAAAAAA1"), pick("BBBBBBB2")],
            };
            word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
            word.cursor = None;
            word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
            word.cursor = None;
            word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addBibliography");
            word.cursor = None;
            word.log.clear();
            word.insert_at = Some(1);
            (state, word)
        };
        let without_ids = |word: &FakeWord| -> Vec<(String, String)> {
            word.fields
                .iter()
                .map(|f| {
                    let id_at = f.code.find("\"citationID\":\"").map(|i| i + 14);
                    let mut code = f.code.clone();
                    if let Some(from) = id_at {
                        let to = from + code[from..].find('"').unwrap();
                        code.replace_range(from..to, "");
                    }
                    // the stand-in's HTML path drops the breaks between bibliography entries
                    (code, f.text.replace(['\r', '\n'], ""))
                })
                .collect()
        };

        let (mut state, mut plain) = built();
        let mut ui = ScriptedUi {
            doc_prefs_q: Vec::new(),
            citation_q: vec![pick("CCCCCCC3")],
        };
        plain.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");

        let (mut state, mut able) = built();
        able.add_picked(&mut state, &db, "CCCCCCC3");

        assert_eq!(without_ids(&able), without_ids(&plain));
        // (but for the session id, random in every new document)
        let data = |word: &FakeWord| {
            let (head, rest) = word.doc_data.split_once("<session id=\"").unwrap();
            format!("{head}{}", rest.split_once('"').unwrap().1)
        };
        assert_eq!(data(&able), data(&plain));
        let count = |word: &FakeWord, name: &str| word.log.iter().filter(|c| *c == name).count();
        assert_eq!(count(&able, "Document.writeFields"), 1, "{:?}", able.log);
        assert_eq!(count(&able, "Field.setText"), 0, "{:?}", able.log);
        assert_eq!(count(&able, "Document.getFieldTexts"), 1, "{:?}", able.log);
        // f1 keeps its number and code: neither its text is asked for nor is it written
        assert!(!able.texts_asked.contains(&"f1".to_owned()), "{:?}", able.texts_asked);
        assert!(able.writes.iter().all(|w| w["id"] != "f1"), "{:?}", able.writes);

        // the citation that gets a new number was typed into: the question comes before anything is written over it
        for (answer, kept) in [(1, true), (0, false)] {
            let (mut state, mut word) = built();
            word.fields[1].text = "(2, my notes)".to_owned();
            word.alert_answer = answer;
            word.add_picked(&mut state, &db, "CCCCCCC3");
            assert_eq!(word.alerts.len(), 1, "{:?}", word.alerts);
            assert_eq!(word.fields[2].text == "(2, my notes)", kept);
        }
        // one that nothing is written to keeps its text without a question
        let (mut state, mut word) = built();
        word.fields[0].text = "(1, my notes)".to_owned();
        word.add_picked(&mut state, &db, "CCCCCCC3");
        assert!(word.alerts.is_empty(), "{:?}", word.alerts);
        assert_eq!(word.fields[0].text, "(1, my notes)");
    }

    /// A reference list that was edited by hand is asked about before it is replaced; a kept one is left alone until a
    /// Refresh asks again. Nothing is asked when the code does not say what was written, or only white space differs.
    #[test]
    fn a_hand_edited_reference_list_is_asked_about_before_it_is_replaced() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, title) in [("AAAAAAA1", "First work"), ("BBBBBBB2", "Second work")] {
            create_item(
                &db,
                json!({ "itemType": "book", "title": title }).as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let pick = |key: &str| {
            Some(CitationChoice {
                items: vec![CitationChoiceItem {
                    key: Some(key.into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
        };
        // one citation and the list; the user then changes the list
        let built = |edit: fn(&str) -> String| {
            let mut ui = ScriptedUi {
                doc_prefs_q: vec![Some(DocPrefsChoice {
                    style: "vancouver".into(),
                    locale: Some("en-US".into()),
                    note_type: Some(1),
                    field_type: Some("Field".into()),
                    ..Default::default()
                })],
                citation_q: vec![pick("AAAAAAA1")],
            };
            let mut state = IntegrationState::new();
            let mut word = FakeWord::new();
            word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
            word.cursor = None;
            word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addBibliography");
            word.cursor = None;
            word.alerts.clear();
            assert!(word.fields[1].code.contains(LIST_TEXT_KEY), "{}", word.fields[1].code);
            word.fields[1].text = edit(&word.fields[1].text);
            (state, word)
        };
        let add = |state: &mut IntegrationState, word: &mut FakeWord| {
            let mut ui = ScriptedUi {
                doc_prefs_q: Vec::new(),
                citation_q: vec![pick("BBBBBBB2")],
            };
            word.cursor = None;
            word.run(state, &db, &MockFormatter, Some(&mut ui), "addCitation");
        };
        let edited = |t: &str| format!("{t} (my note)");

        let (mut state, mut word) = built(edited);
        let mine = word.fields[1].text.clone();
        add(&mut state, &mut word);
        assert_eq!(word.alerts, [LIST_QUESTION]);
        assert_eq!(word.fields[1].text, mine);
        assert!(word.fields[1].code.contains(LIST_KEPT_KEY));
        // kept: later citations do not ask, and the list stays
        add(&mut state, &mut word);
        assert_eq!(word.alerts.len(), 1, "{:?}", word.alerts);
        assert_eq!(word.fields[1].text, mine);
        // a Refresh asks again; "no" replaces the list and forgets the choice
        word.alert_answer = 0;
        word.run(&mut state, &db, &MockFormatter, None, "refresh");
        assert_eq!(word.alerts.len(), 2, "{:?}", word.alerts);
        assert!(!word.fields.iter().any(|f| f.text.contains("my note")));
        assert!(!word.fields.iter().any(|f| f.code.contains(LIST_KEPT_KEY)));

        // the same value as the sidebar's (word/sidebar/test/fields.test.ts): both write these documents
        let shown = "1.\tSmith J. A study\u{2011}title \u{2013} pp.\u{a0}1\u{ad}-9.\r2.\u{b}Müller Ω. Ein Titel\u{1e}2.";
        assert_eq!(list_fingerprint(shown).as_deref(), Some("50:0e6cb86317b4cbcb"));

        // breaks, tabs and hyphen forms are not edits
        let (mut state, mut word) = built(|t| format!("\t{}\u{a0}\u{b}", t.replace('-', "\u{1e}")));
        add(&mut state, &mut word);
        assert!(word.alerts.is_empty(), "{:?}", word.alerts);

        // without the fingerprint nothing is known: replaced, not asked
        let (mut state, mut word) = built(edited);
        word.fields[1].code = "BIBL {\"uncited\":[],\"omitted\":[],\"custom\":[]} CSL_BIBLIOGRAPHY".to_owned();
        add(&mut state, &mut word);
        assert!(word.alerts.is_empty(), "{:?}", word.alerts);
        assert!(!word.fields[1].text.contains("my note"));

        // deleting an entry from a multi-entry list triggers the question and keeps the deletion
        let (mut state, mut word) = built(|t| t.to_owned());
        add(&mut state, &mut word);
        assert!(word.alerts.is_empty());
        let bibl_idx = word.fields.iter().position(|f| f.code.contains("BIBL")).unwrap();
        let before_del = word.fields[bibl_idx].text.clone();
        let cut = before_del.find("Second work").expect("second entry in list");
        let first_only = before_del[..cut].trim_end().to_owned();
        assert_ne!(first_only, before_del);
        word.fields[bibl_idx].text = first_only.clone();
        word.alert_answer = 1;
        word.add_picked(&mut state, &db, "AAAAAAA1");
        assert_eq!(word.alerts, [LIST_QUESTION]);
        assert_eq!(word.fields[bibl_idx].text, first_only);
        assert!(word.fields[bibl_idx].code.contains(LIST_KEPT_KEY));
    }

    /// Rich bibliography formatter simulating numbered tabs, links/URLs, italics, non-breaking spaces,
    /// dashes, and non-Latin text (Greek, Cyrillic, Japanese, Arabic) across RTF and HTML clients.
    struct RichBiblFormatter;

    impl IntegrationFormatter for RichBiblFormatter {
        fn quick_copy_settings(&self, _db: &dyn SqlBackend) -> (String, String) {
            ("vancouver".to_owned(), "en-US".to_owned())
        }

        fn resolve_style(&self, style_id: &str) -> CoreResult<StyleInfo> {
            Ok(StyleInfo {
                xml: "<style class=\"in-text\"><bibliography/></style>".to_owned(),
                default_locale: Some("en-US".to_owned()),
                xclass: "in-text".to_owned(),
                title: style_id.to_owned(),
                has_bibliography: true,
            })
        }

        fn format_document(
            &self,
            _doc_id: &str,
            _style_id: &str,
            _locale: &str,
            citations: &[DocCitationInput],
            csl_by_id: &BTreeMap<String, Map<String, Value>>,
            _uncited: &[String],
            _omitted: &[String],
            _custom: &BTreeMap<String, Vec<Run>>,
        ) -> CoreResult<FormatDocumentOutput> {
            let mut map = BTreeMap::new();
            let mut order: Vec<String> = Vec::new();
            for c in citations {
                let mut nums = Vec::new();
                for it in &c.items {
                    let pos = if let Some(p) = order.iter().position(|x| x == &it.id) {
                        p + 1
                    } else {
                        order.push(it.id.clone());
                        order.len()
                    };
                    nums.push(pos.to_string());
                }
                map.insert(
                    c.citation_id.clone(),
                    vec![Run {
                        t: format!("({})", nums.join(",")),
                        ..Default::default()
                    }],
                );
            }
            let entries = order
                .into_iter()
                .enumerate()
                .map(|(i, id)| {
                    let title = csl_by_id
                        .get(&id)
                        .and_then(|c| c.get("title"))
                        .and_then(Value::as_str)
                        .unwrap_or("Untitled");
                    let html = format!(
                        "<div class=\"csl-left-margin\">{}. </div><div class=\"csl-right-inline\">Müller Ω, <i>Journal of Ελληνικά &amp; 日本語 ({title})</i>. Кириллица العربية\u{200f}; pp.\u{a0}1\u{2013}9. <a href=\"https://doi.org/10.1000/abc-{}\">https://doi.org/10.1000/abc-{}</a></div>",
                        i + 1,
                        i + 1,
                        i + 1
                    );
                    let runs = html_to_runs(&html);
                    FormattedBibEntry {
                        ids: vec![id],
                        runs: runs.clone(),
                        default_runs: runs,
                        omitted: false,
                        custom: false,
                    }
                })
                .collect();
            Ok(FormatDocumentOutput {
                citations: map,
                bibliography: Some(FormattedBibliography {
                    all: entries,
                    layout: BibliographyLayout {
                        second_field_align: Some(SecondFieldAlign::Flush),
                        ..Default::default()
                    },
                }),
            })
        }

        fn format_single(
            &self,
            _style_id: &str,
            _locale: &str,
            _citation: &DocCitationInput,
            _csl_by_id: &BTreeMap<String, Map<String, Value>>,
        ) -> CoreResult<Vec<Run>> {
            Ok(vec![Run {
                t: "(1)".to_owned(),
                ..Default::default()
            }])
        }
    }

    #[test]
    fn untouched_bibliography_never_asks_across_libreoffice_wordcraft_and_google_docs() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, title) in [("AAAAAAA1", "First work"), ("BBBBBBB2", "Second work")] {
            create_item(
                &db,
                json!({ "itemType": "book", "title": title }).as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let pick = |k: &str| {
            Some(CitationChoice {
                items: vec![CitationChoiceItem {
                    key: Some(k.to_owned()),
                    ..Default::default()
                }],
                ..Default::default()
            })
        };

        // Simulate each client's real outputFormat and what it reads back after save, close, and reopen:
        // - LibreOffice (RTF, \r\n paragraphs, \t tab, NBSP, auto-linked URL plain text, trailing \r\n)
        // - WordCraft (RTF, \n paragraphs, space instead of tab, ASCII hyphen, plain URL)
        // - Google Docs (HTML, \n paragraphs, spaces for tabs/NBSP, auto-linked URL plain text, \u{200f} stripped)
        let cases: &[(&str, &str, fn(&str) -> String)] = &[
            ("libreoffice", "rtf", |written| {
                let plain = runs_to_plain(&rtf_to_runs(written));
                format!("{}\r\n", plain.replace('\n', "\r\n"))
            }),
            ("wordcraft", "rtf", |written| {
                let plain = runs_to_plain(&rtf_to_runs(written));
                plain.replace('\t', " ").replace('\u{2013}', "-").replace('\u{a0}', " ")
            }),
            ("google-docs", "html", |written| {
                let plain = runs_to_plain(&html_to_runs(written));
                format!("{}\n", plain.replace('\t', " ").replace('\u{a0}', " ").replace('\u{200f}', ""))
            }),
        ];

        for &(client_name, fmt, client_readback) in cases {
            let mut state = IntegrationState::new();
            let mut client = FakeWord::new();
            client.output_format = fmt.to_owned();

            let mut ui = ScriptedUi {
                doc_prefs_q: vec![Some(DocPrefsChoice {
                    style: "vancouver".to_owned(),
                    locale: Some("en-US".to_owned()),
                    field_type: Some("ReferenceMark".to_owned()),
                    note_type: Some(0),
                    automatic_journal_abbreviations: Some(true),
                    delay_citation_updates: Some(false),
                })],
                citation_q: vec![pick("AAAAAAA1")],
            };
            client.run(&mut state, &db, &RichBiblFormatter, Some(&mut ui), "addCitation");
            client.cursor = None;
            client.run(&mut state, &db, &RichBiblFormatter, Some(&mut ui), "addBibliography");
            client.cursor = None;
            assert!(client.alerts.is_empty(), "{client_name}: initial alerts {:?}", client.alerts);

            // Simulate save, close, and reopen with a brand-new IntegrationState and the client's read-back wire text.
            let bib = client.fields.iter_mut().find(|f| f.code.contains("BIBL")).unwrap();
            assert!(bib.code.contains(LIST_TEXT_KEY), "{client_name}: missing zincText in {}", bib.code);
            bib.text = client_readback(&bib.text);

            let mut reopened_state = IntegrationState::new();
            let mut ui2 = ScriptedUi {
                doc_prefs_q: Vec::new(),
                citation_q: vec![pick("BBBBBBB2")],
            };
            client.run(&mut reopened_state, &db, &RichBiblFormatter, Some(&mut ui2), "addCitation");
            assert!(
                client.alerts.is_empty(),
                "{client_name}: untouched list falsely asked after reopen: {:?}",
                client.alerts
            );

            // Confirm an actual user edit in the same reopened client DOES trigger the question.
            let bib2 = client.fields.iter_mut().find(|f| f.code.contains("BIBL")).unwrap();
            bib2.text = format!("{} (reviewer note)", client_readback(&bib2.text));
            let mut ui3 = ScriptedUi {
                doc_prefs_q: Vec::new(),
                citation_q: vec![pick("AAAAAAA1")],
            };
            client.run(&mut reopened_state, &db, &RichBiblFormatter, Some(&mut ui3), "refresh");
            assert_eq!(client.alerts, [LIST_QUESTION], "{client_name}: edited list must ask");
        }
    }

    /// A wrong hasBibliography flag in document preferences (e.g. after Ctrl+Z, which Word does not revert on
    /// CustomDocumentProperties) does no harm in either direction and is corrected when a citation is added.
    #[test]
    fn wrong_has_bibliography_does_no_harm_and_is_corrected() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, title) in [("AAAAAAA1", "First work"), ("BBBBBBB2", "Second work")] {
            create_item(
                &db,
                json!({ "itemType": "book", "title": title }).as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let pick = |key: &str| {
            Some(CitationChoice {
                items: vec![CitationChoiceItem {
                    key: Some(key.into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
        };

        // Case 1: prefs claim hasBibliography="1", but there is no bibliography field in the document.
        let mut state = IntegrationState::new();
        let mut word = FakeWord::new();
        let mut prefs = default_prefs("vancouver", "en-US");
        prefs.has_bibliography = true;
        word.doc_data = build_prefs_xml(&prefs, None);
        word.add_picked(&mut state, &db, "AAAAAAA1");
        assert_eq!(word.fields.len(), 1);
        assert_eq!(word.fields[0].text, "(1)");
        assert!(!parse_prefs_xml(Some(&word.doc_data)).unwrap().has_bibliography);

        // Case 2: prefs claim hasBibliography="0", but a bibliography field exists in the document.
        let mut state = IntegrationState::new();
        let mut word = FakeWord::new();
        let mut ui = ScriptedUi {
            doc_prefs_q: vec![Some(DocPrefsChoice {
                style: "vancouver".into(),
                locale: Some("en-US".into()),
                note_type: Some(1),
                field_type: Some("Field".into()),
                ..Default::default()
            })],
            citation_q: vec![pick("AAAAAAA1")],
        };
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
        word.cursor = None;
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addBibliography");
        let mut stale = parse_prefs_xml(Some(&word.doc_data)).unwrap();
        stale.has_bibliography = false;
        word.doc_data = build_prefs_xml(&stale, None);

        word.add_picked(&mut state, &db, "BBBBBBB2");
        assert!(parse_prefs_xml(Some(&word.doc_data)).unwrap().has_bibliography);
        let bibl = word.fields.iter().find(|f| f.code.contains("BIBL")).unwrap();
        assert!(bibl.text.contains("Second work"), "{}", bibl.text);
    }

    /// `doc_copy` emits a single-range `bibEdit` only when a matching prior bibliography copy exists
    /// for the same style/locale, and falls back to whole-list writes otherwise (and drops the copy on error).
    #[test]
    fn single_range_bibliography_edit_uses_doc_copy_and_falls_back_safely() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, title) in [
            ("AAAAAAA1", "Alpha work"),
            ("BBBBBBB2", "Beta work"),
            ("CCCCCCC3", "Gamma work"),
            ("DDDDDDD4", "Delta work"),
        ] {
            create_item(
                &db,
                json!({ "itemType": "book", "title": title }).as_object().unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let pick = |key: &str| {
            Some(CitationChoice {
                items: vec![CitationChoiceItem {
                    key: Some(key.into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
        };
        let mut state = IntegrationState::new();
        let mut word = FakeWord::new();
        let mut ui = ScriptedUi {
            doc_prefs_q: vec![Some(DocPrefsChoice {
                style: "vancouver".into(),
                locale: Some("en-US".into()),
                note_type: Some(1),
                field_type: Some("Field".into()),
                ..Default::default()
            })],
            citation_q: vec![pick("AAAAAAA1")],
        };
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
        word.cursor = None;
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addBibliography");
        // 1. After addBibliography stored DocCopy, appending a second citation emits bibEdit at start=1, removed=0, total=1.
        let bib_idx = word.fields.iter().position(|f| f.code.contains("BIBL")).unwrap();
        assert_eq!(word.fields[bib_idx].text, "Alpha work");
        word.cursor = None;
        word.insert_at = Some(1); // before BIBL
        word.add_picked(&mut state, &db, "BBBBBBB2");
        let bib_write = word.writes.iter().find(|w| w["bibliography"] == true).unwrap();
        let edit = bib_write.get("bibEdit").expect("expected bibEdit when copy matches");
        assert_eq!(edit["start"], 1);
        assert_eq!(edit["removed"], 0);
        assert_eq!(edit["total"], 1);
        assert_eq!(edit["entries"].as_array().unwrap().len(), 1);

        // 2. If document text does not match DocCopy, bibEdit is omitted (whole-list rewrite).
        word.writes.clear();
        let bib_idx = word.fields.iter().position(|f| f.code.contains("BIBL")).unwrap();
        word.fields[bib_idx].text = "Alpha work\rBeta work EXTRA".to_owned();
        word.alert_answer = 0; // Replace
        word.insert_at = Some(2);
        word.add_picked(&mut state, &db, "CCCCCCC3");
        let bib_write = word.writes.iter().find(|w| w["bibliography"] == true).unwrap();
        assert!(bib_write.get("bibEdit").is_none(), "mismatch must rewrite whole list: {bib_write}");

        // 3. After successful rewrite, DocCopy is refreshed; inserting at start emits bibEdit at start=0.
        word.writes.clear();
        let bib_idx = word.fields.iter().position(|f| f.code.contains("BIBL")).unwrap();
        word.fields[bib_idx].text = "Alpha work\rBeta work\rGamma work".to_owned();
        word.insert_at = Some(0);
        word.add_picked(&mut state, &db, "DDDDDDD4");
        let bib_write = word.writes.iter().find(|w| w["bibliography"] == true).unwrap();
        let edit = bib_write.get("bibEdit").expect("expected bibEdit after refreshed copy");
        assert_eq!(edit["start"], 0);
        assert_eq!(edit["removed"], 0);
        assert_eq!(edit["total"], 3);
        assert_eq!(edit["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn http_dialog_queue_with_secret_and_503() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Paper B" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("BBBBBBB2".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let mut state = IntegrationState::new();
        let fmt = MockFormatter;
        let mut word = FakeWord::new();
        word.doc_data = build_prefs_xml(&default_prefs("vancouver", "en-US"), None);

        // Poll once so UI is considered available
        let _ = state.poll_dialogs(1000);
        let mut cmd = state.exec_command("addEditCitation", 1000).unwrap();
        // Concurrent command gets 503
        assert_eq!(state.exec_command("refresh", 1000).unwrap_err().0, 503);

        // Drive until WaitingForDialog
        let dlg = loop {
            let ans = word.handle(&cmd.command, &cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 1000).unwrap() {
                StepOutput::ClientCommand(next) => cmd = next,
                StepOutput::WaitingForDialog(d) => break d,
                StepOutput::Completed => panic!("unexpected complete"),
            }
        };
        assert_eq!(dlg.kind, DialogKind::Citation);

        // Wrong secret rejected with 403
        assert_eq!(
            state
                .answer_dialog(&db, &fmt, &dlg.id, "wrong", None, 1000)
                .unwrap_err()
                .0,
            403
        );
        // Correct secret resumes
        let next = state
            .answer_dialog(
                &db,
                &fmt,
                &dlg.id,
                &dlg.secret,
                Some(json!({ "items": [{ "key": "BBBBBBB2" }] })),
                1000,
            )
            .unwrap()
            .unwrap();
        cmd = next;
        loop {
            if cmd.command == "Document.complete" {
                break;
            }
            let ans = word.handle(&cmd.command, &cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 1000).unwrap() {
                StepOutput::ClientCommand(n) => cmd = n,
                _ => break,
            }
        }
        assert_eq!(word.fields.len(), 1);
        assert_eq!(word.fields[0].text, "(1)");
    }

    #[test]
    fn parse_field_code_matches_upstream_zotero_variants() {
        // 1. CITATION keyword + LibreOffice RND suffix + numeric locator/label + legacy uri + bool coercion
        let lo_citation = concat!(
            r#"ADDIN ZOTERO_CITATION CSL_ITEM {"#,
            r#""citationID":12345,"#,
            r#""properties":{"noteIndex":"0","dontUpdate":0,"unsorted":1,"plainCitation":"(Smith, 2020)"},"#,
            r#""citationItems":[{"#,
            r#""id":99,"#,
            r#""uris":null,"#,
            r#""uri":"http://zotero.org/users/12345/items/ABCD1234","#,
            r#""locator":42,"#,
            r#""label":0,"#,
            r#""suppressAuthor":true,"#,
            r#""author-only":1,"#,
            r#""itemData":{"title":"Real World Paper","shortTitle":"Short","issued":{"date-parts":[["2020"]]}}"#,
            r#"}]"#,
            r#"} RNDa1b2c3d4e5"#
        );
        let ParsedFieldCode::Item(data) = parse_field_code(lo_citation).expect("parse LO citation")
        else {
            panic!("expected Item");
        };
        assert_eq!(data.citation_id, "12345");
        assert_eq!(data.properties.note_index, Some(0));
        assert_eq!(data.properties.dont_update, Some(false));
        assert_eq!(data.properties.unsorted, Some(true));
        assert_eq!(data.citation_items.len(), 1);
        let ci = &data.citation_items[0];
        assert_eq!(ci.uris, vec!["http://zotero.org/users/12345/items/ABCD1234"]);
        assert_eq!(ci.locator.as_deref(), Some("42"));
        assert_eq!(ci.label.as_deref(), Some("page"));
        assert_eq!(ci.suppress_author, Some(true));
        assert_eq!(ci.author_only, Some(true));
        assert_eq!(
            ci.item_data
                .as_ref()
                .and_then(|m| m.get("title-short"))
                .and_then(Value::as_str),
            Some("Short")
        );

        // 2. Lowercase prefix + missing citationID + properties: null + numeric suppress-author
        let lower = r#"addin zotero_item csl_citation {"properties":null,"citationItems":[{"itemID":7,"suppress-author":1,"locatorType":"chapter","locator":"3"}]}"#;
        let ParsedFieldCode::Item(data2) = parse_field_code(lower).expect("parse lowercase") else {
            panic!("expected Item");
        };
        assert!(!data2.citation_id.is_empty());
        assert_eq!(data2.citation_items[0].id, json!(7));
        assert_eq!(data2.citation_items[0].label.as_deref(), Some("chapter"));
        assert_eq!(data2.citation_items[0].locator.as_deref(), Some("3"));
        assert_eq!(data2.citation_items[0].suppress_author, Some(true));

        // 3. Mac Word All Caps corruption recovery (`CITATIONID` / `CITATIONITEMS` / `PROPERTIES`)
        let all_caps = r#"ADDIN ZOTERO_ITEM CSL_CITATION {"CITATIONID":"C1","PROPERTIES":{"NOTEINDEX":2,"UNSORTED":true},"CITATIONITEMS":[{"ID":55,"URIS":["CORRUPTED"],"ITEMDATA":{"TITLE":"BAD"}}],"SCHEMA":"HTTPS://..."}"#;
        let ParsedFieldCode::Item(data3) = parse_field_code(all_caps).expect("parse all-caps")
        else {
            panic!("expected Item");
        };
        assert_eq!(data3.citation_id, "C1");
        assert_eq!(data3.properties.note_index, Some(2));
        assert_eq!(data3.properties.unsorted, Some(true));
        assert_eq!(data3.citation_items[0].id, json!(55));
        assert!(data3.citation_items[0].uris.is_empty());
        assert!(data3.citation_items[0].item_data.is_none());

        // 4. Zotero 2.1b1 double-brace repair
        let dbl = r#"ADDIN ZOTERO_ITEM CSL_CITATION {{"citationID":"x1","properties":{},"citationItems":[{"id":1}]}}"#;
        assert!(matches!(parse_field_code(dbl), Some(ParsedFieldCode::Item(_))));

        // 5. Wire code that already includes `ADDIN ZOTERO_` must never double-prefix
        assert!(matches!(
            parse_wire_field_code(lo_citation),
            Some(ParsedFieldCode::Item(_))
        ));

        // 6. Bibliography with LibreOffice RND suffix
        let bibl = r#"ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY RNDabc1234567"#;
        assert!(matches!(parse_field_code(bibl), Some(ParsedFieldCode::Bibl(_))));

        // 7. Malformed structural shapes must still be rejected (docfields fuzz regressions)
        for bad in [
            r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":[null],"properties":{}}"#,
            r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":[],"properties":"x"}"#,
            r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":[{"id":1,"uris":"u"}]}"#,
            "ADDIN ZOTERO_BIBL null CSL_BIBLIOGRAPHY",
        ] {
            assert!(parse_field_code(bad).is_none(), "must reject: {bad}");
        }

        // 8. Exact round-trip of empty strings in uris and label
        let rt = r#"ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"idmxvicy","properties":{},"citationItems":[{"id":"","uris":["","; a"],"label":""}]}"#;
        let ParsedFieldCode::Item(rt_data) = parse_field_code(rt).expect("parse roundtrip") else {
            panic!("expected Item");
        };
        assert_eq!(rt_data.citation_items[0].uris, vec!["", "; a"]);
        assert_eq!(rt_data.citation_items[0].label.as_deref(), Some(""));
    }

    #[test]
    fn edit_existing_citation_populates_string_year_and_preserves_synced_uris() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Clinical Outcomes Study",
                "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": "Lovelace"}],
                "date": "2023"
            })
            .as_object()
            .unwrap(),
            None,
            CreateItemOptions {
                key: Some("AAAAAAA1".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let mut state = IntegrationState::new();
        let fmt = MockFormatter;
        let mut word = FakeWord::new();
        word.doc_data = build_prefs_xml(&default_prefs("vancouver", "en-US"), None);
        // Existing field created by official Zotero with a synced user URI, numeric locator,
        // string date-parts year, and an embedded-only second item not in the local library.
        let existing_code = concat!(
            r#"ITEM CSL_CITATION {"#,
            r#""citationID":"zot12345","#,
            r#""properties":{"formattedCitation":"(1,2)","plainCitation":"(1,2)","noteIndex":0},"#,
            r#""citationItems":["#,
            r#"{"id":401,"uris":["http://zotero.org/users/987654/items/AAAAAAA1"],"locator":15,"label":0,"itemData":{"id":401,"title":"Clinical Outcomes Study","author":[{"family":"Lovelace","given":"Ada"}],"issued":{"date-parts":[["2023"]]}}},"#,
            r#"{"id":402,"uris":["http://zotero.org/users/987654/items/EMBEDDED"],"itemData":{"id":402,"title":"Coauthor Embedded Ref","editor":[{"family":"Turing","given":"Alan"}],"issued":{"date-parts":[["2021"]]}}}"#,
            r#"]}"#
        );
        word.fields.push(WireField {
            id: "f1".to_owned(),
            code: existing_code.to_owned(),
            text: "(1,2)".to_owned(),
            note_index: Some(0),
            note_type: Some(0),
            adjacent: None,
        });
        word.cursor = Some("f1".to_owned());

        let _ = state.poll_dialogs(1000);
        let mut cmd = state.exec_command("addEditCitation", 1000).unwrap();
        let dlg = loop {
            let ans = word.handle(&cmd.command, &cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 1000).unwrap() {
                StepOutput::ClientCommand(next) => cmd = next,
                StepOutput::WaitingForDialog(d) => break d,
                StepOutput::Completed => panic!("expected citation dialog"),
            }
        };
        assert_eq!(dlg.kind, DialogKind::Citation);
        let items = dlg.payload["items"].as_array().expect("items array");
        assert_eq!(items.len(), 2, "both existing cited items must appear in dialog");
        assert_eq!(items[0]["key"], json!("AAAAAAA1"));
        assert_eq!(items[0]["title"], json!("Clinical Outcomes Study"));
        assert_eq!(items[0]["creators"], json!("Lovelace"));
        assert_eq!(items[0]["year"], json!("2023"));
        assert_eq!(items[0]["locator"], json!("15"));
        assert_eq!(items[0]["label"], json!("page"));
        assert_eq!(items[1]["key"], Value::Null);
        assert_eq!(items[1]["title"], json!("Coauthor Embedded Ref"));
        assert_eq!(items[1]["creators"], json!("Turing"));
        assert_eq!(items[1]["year"], json!("2021"));

        // Submit edited locator on item 0 while keeping embedded item 1.
        let mut cmd = state
            .answer_dialog(
                &db,
                &fmt,
                &dlg.id,
                &dlg.secret,
                Some(json!({
                    "items": [
                        { "key": "AAAAAAA1", "existing": 0, "locator": "20-22", "label": "page" },
                        { "existing": 1 }
                    ]
                })),
                1000,
            )
            .unwrap()
            .unwrap();
        loop {
            if cmd.command == "Document.complete" {
                break;
            }
            let ans = word.handle(&cmd.command, &cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 1000).unwrap() {
                StepOutput::ClientCommand(n) => cmd = n,
                _ => break,
            }
        }
        assert_eq!(word.fields.len(), 1, "must edit in place without duplicating field");
        let ParsedFieldCode::Item(updated) =
            parse_wire_field_code(&word.fields[0].code).expect("updated code parses")
        else {
            panic!("expected Item");
        };
        assert_eq!(updated.citation_id, "zot12345");
        assert_eq!(updated.citation_items.len(), 2);
        assert_eq!(updated.citation_items[0].locator.as_deref(), Some("20-22"));
        assert!(
            updated.citation_items[0]
                .uris
                .contains(&"http://zotero.org/users/987654/items/AAAAAAA1".to_owned()),
            "synced Zotero URI must be preserved: {:?}",
            updated.citation_items[0].uris
        );
    }

    #[test]
    fn corrupt_existing_citation_prompts_and_cancel_preserves_field() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let mut state = IntegrationState::new();
        let fmt = MockFormatter;
        let mut word = FakeWord::new();
        word.doc_data = build_prefs_xml(&default_prefs("vancouver", "en-US"), None);
        word.fields.push(WireField {
            id: "f1".to_owned(),
            code: "ITEM CSL_CITATION {corrupted json".to_owned(),
            text: "(1)".to_owned(),
            note_index: Some(0),
            note_type: Some(0),
            adjacent: None,
        });
        word.cursor = Some("f1".to_owned());
        word.alert_answer = 0; // Cancel

        let mut ui = ScriptedUi {
            doc_prefs_q: Vec::new(),
            citation_q: Vec::new(),
        };
        word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditCitation");
        assert_eq!(word.alerts.len(), 1, "corrupt ITEM field should prompt user");
        assert!(word.alerts[0].contains("corrupted"));
        assert_eq!(word.fields.len(), 1, "Cancel must NOT delete existing corrupt field");
        assert!(!word.log.iter().any(|c| c == "Field.delete"));
    }

    #[test]
    fn proof_citation_hand_edit_dont_update_invariance_across_refresh_and_style_switch() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, item_type, title) in [
            ("AAAAAAA1", "journalArticle", "Deep learning for radiology"),
            ("BBBBBBB2", "book", "Surgical anatomy"),
            ("CCCCCCC3", "journalArticle", "Transplant immunology"),
        ] {
            create_item(
                &db,
                json!({ "itemType": item_type, "title": title })
                    .as_object()
                    .unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        let mut state = IntegrationState::new();
        let fmt = MockFormatter;
        let mut word = FakeWord::new();
        let mut ui = ScriptedUi {
            doc_prefs_q: vec![
                Some(DocPrefsChoice {
                    style: "vancouver".into(),
                    locale: Some("en-US".into()),
                    note_type: Some(1),
                    field_type: Some("Field".into()),
                    ..Default::default()
                }),
                Some(DocPrefsChoice {
                    style: "apa".into(),
                    locale: Some("en-US".into()),
                    note_type: Some(1),
                    field_type: Some("Field".into()),
                    ..Default::default()
                }),
            ],
            citation_q: vec![
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("AAAAAAA1".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("BBBBBBB2".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("CCCCCCC3".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
            ],
        };

        // 1. Insert 3 normal citations + a bibliography under vancouver
        word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditCitation");
        word.cursor = None;
        word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditCitation");
        word.cursor = None;
        word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditCitation");
        word.cursor = None;
        word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditBibliography");
        assert_eq!(word.fields.len(), 4);
        assert_eq!(word.fields[0].text, "(1)");
        assert_eq!(word.fields[1].text, "(2)");
        assert_eq!(word.fields[2].text, "(3)");
        assert!(word.fields[3].text.contains("Deep learning for radiology"));

        // 2. Hand-edit field f2 and insert an already-frozen dont_update: Some(true) field before bibliography
        let hand_edited_text = "(Hand-Edited Smith, 2020, emphasis added)";
        let prefrozen_text = "[Frozen Manual Citation]";
        let f2_id = word.fields[1].id.clone();
        word.fields[1].text = hand_edited_text.to_owned();
        let prefrozen_code = concat!(
            r#"ITEM CSL_CITATION {"#,
            r#""citationID":"frz99999","#,
            r#""properties":{"formattedCitation":"(3)","plainCitation":"(3)","noteIndex":0,"dontUpdate":true,"custom":"[Frozen Manual Citation]"},"#,
            r#""citationItems":[{"id":303,"uris":["http://zotero.org/users/local/znlocal0/items/CCCCCCC3"]}]}"#
        );
        word.fields.insert(
            3,
            WireField {
                id: "f_frozen".to_owned(),
                code: prefrozen_code.to_owned(),
                text: prefrozen_text.to_owned(),
                note_index: Some(0),
                note_type: Some(0),
                adjacent: Some(Value::Bool(false)),
            },
        );

        // 3. Refresh: user confirms "keep changes" (alert_answer = 1) -> f2 freezes with dont_update = true
        word.alert_answer = 1;
        word.set_text_ids.clear();
        word.alerts.clear();
        word.run(&mut state, &db, &fmt, Some(&mut ui), "refresh");
        assert!(
            word.alerts.iter().any(|a| a.contains("edited")),
            "expected hand-edit confirmation alert"
        );
        assert_eq!(word.fields[1].text, hand_edited_text);
        assert_eq!(word.fields[3].text, prefrozen_text);
        assert!(!word.set_text_ids.contains(&f2_id));
        assert!(!word.set_text_ids.iter().any(|id| id == "f_frozen"));

        let ParsedFieldCode::Item(f2_after_refresh) =
            parse_wire_field_code(&word.fields[1].code).expect("f2 parses")
        else {
            panic!("expected Item for f2");
        };
        assert_eq!(f2_after_refresh.properties.dont_update, Some(true));

        // 4. SetDocPrefs style switch (vancouver -> apa, triggers UpdateMode::Reset)
        word.set_text_ids.clear();
        word.alerts.clear();
        word.run(&mut state, &db, &fmt, Some(&mut ui), "setDocPrefs");
        assert_eq!(
            word.fields[0].text, "(Smith & Jones, 2020)",
            "non-frozen field 0 must reformat under APA"
        );
        assert_eq!(
            word.fields[2].text, "(Smith & Jones, 2020)",
            "non-frozen field 2 must reformat under APA"
        );
        assert_eq!(
            word.fields[1].text, hand_edited_text,
            "frozen hand-edited field must never be overwritten on SetDocPrefs"
        );
        assert_eq!(
            word.fields[3].text, prefrozen_text,
            "pre-frozen field must never be overwritten on SetDocPrefs"
        );
        assert!(
            !word.set_text_ids.contains(&f2_id),
            "Field.setText must never target frozen f2 during SetDocPrefs"
        );
        assert!(
            !word.set_text_ids.iter().any(|id| id == "f_frozen"),
            "Field.setText must never target pre-frozen field during SetDocPrefs"
        );

        // 5. Mutate library item metadata and run a second Refresh: frozen fields stay immutable, bibliography updates
        db.execute(
            "UPDATE items SET data = json_set(data, '$.title', ?) WHERE key = ?",
            &[
                zn_base::traits::SqlValue::Text("Deep learning for radiology (2nd ed)".to_owned()),
                zn_base::traits::SqlValue::Text("AAAAAAA1".to_owned()),
            ],
        )
        .unwrap();
        word.set_text_ids.clear();
        word.alerts.clear();
        word.run(&mut state, &db, &fmt, Some(&mut ui), "refresh");
        assert!(word.alerts.is_empty(), "already-frozen fields must not re-prompt");
        assert_eq!(word.fields[0].text, "(Smith & Jones, 2020)");
        assert_eq!(word.fields[2].text, "(Smith & Jones, 2020)");
        assert_eq!(word.fields[1].text, hand_edited_text);
        assert_eq!(word.fields[3].text, prefrozen_text);
        assert!(!word.set_text_ids.contains(&f2_id));
        assert!(!word.set_text_ids.iter().any(|id| id == "f_frozen"));
        assert!(
            word.fields[4].text.contains("Deep learning for radiology (2nd ed)"),
            "bibliography must update cleanly during refresh"
        );
        for frozen_idx in [1usize, 3usize] {
            let ParsedFieldCode::Item(parsed) =
                parse_wire_field_code(&word.fields[frozen_idx].code).expect("frozen parses")
            else {
                panic!("expected Item");
            };
            assert_eq!(parsed.properties.dont_update, Some(true));
        }
        assert!(!state.in_progress());
    }

    #[test]
    fn proof_adjacent_citation_merge_preserves_all_work_locator_prefix_suffix_tuples() {
        type Tuple7 = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            bool,
            bool,
        );
        let extract_tuples = |data: &CitationData| -> Vec<Tuple7> {
            data.citation_items
                .iter()
                .map(|ci| {
                    let uri = ci.uris.first().cloned().unwrap_or_default();
                    (
                        uri,
                        ci.locator.clone(),
                        ci.label.clone(),
                        ci.prefix.clone(),
                        ci.suffix.clone(),
                        ci.suppress_author == Some(true),
                        ci.author_only == Some(true),
                    )
                })
                .collect()
        };

        let make_single = |cid: &str, t: &Tuple7| -> CitationData {
            CitationData {
                citation_id: cid.to_owned(),
                properties: CitationProperties {
                    note_index: Some(0),
                    ..Default::default()
                },
                citation_items: vec![CitationItem {
                    id: Value::from(1),
                    uris: vec![t.0.clone()],
                    item_data: None,
                    locator: t.1.clone(),
                    label: t.2.clone(),
                    prefix: t.3.clone(),
                    suffix: t.4.clone(),
                    suppress_author: t.5.then_some(true),
                    author_only: t.6.then_some(true),
                    extra: Map::new(),
                }],
                schema: Some(CITATION_SCHEMA.to_owned()),
                extra: Map::new(),
            }
        };

        // Part A: Exhaustive combinatorial 2-way and 3-way merge_citation_data proof
        let uri_a = "http://zotero.org/users/local/znlocal0/items/AAAAAAA1".to_owned();
        let uri_b = "http://zotero.org/users/local/znlocal0/items/BBBBBBB2".to_owned();
        let uri_c = "http://zotero.org/users/local/znlocal0/items/CCCCCCC3".to_owned();

        // Single-dimension variations around a base tuple (every field must be distinguished)
        let base: Tuple7 = (
            uri_a.clone(),
            Some("10".to_owned()),
            Some("page".to_owned()),
            Some("see ".to_owned()),
            Some(" passim".to_owned()),
            false,
            false,
        );
        let variants: Vec<Tuple7> = vec![
            (uri_b.clone(), base.1.clone(), base.2.clone(), base.3.clone(), base.4.clone(), false, false),
            (uri_a.clone(), Some("11".to_owned()), base.2.clone(), base.3.clone(), base.4.clone(), false, false),
            (uri_a.clone(), base.1.clone(), Some("chapter".to_owned()), base.3.clone(), base.4.clone(), false, false),
            (uri_a.clone(), base.1.clone(), base.2.clone(), Some("cf. ".to_owned()), base.4.clone(), false, false),
            (uri_a.clone(), base.1.clone(), base.2.clone(), base.3.clone(), Some(" note 1".to_owned()), false, false),
            (uri_a.clone(), base.1.clone(), base.2.clone(), base.3.clone(), base.4.clone(), true, false),
            (uri_a.clone(), base.1.clone(), base.2.clone(), base.3.clone(), base.4.clone(), false, true),
            (uri_a.clone(), base.1.clone(), base.2.clone(), base.3.clone(), base.4.clone(), true, true),
            (uri_c.clone(), None, None, None, None, false, false),
        ];

        // 2-way merges: every distinct pair preserves both in exact reading order [a, b]
        let c_base = make_single("base", &base);
        for (idx, v) in variants.iter().enumerate() {
            let c_var = make_single(&format!("v{idx}"), v);
            let merged = merge_citation_data(&c_base, &[&c_var]);
            assert_eq!(
                extract_tuples(&merged),
                vec![base.clone(), v.clone()],
                "2-way merge dropped or reordered tuple at variant {idx}"
            );
            // Exact duplicate appended third must be deduplicated without altering order
            let dup = make_single("dup", v);
            let merged_dup = merge_citation_data(&c_base, &[&c_var, &dup]);
            assert_eq!(extract_tuples(&merged_dup), vec![base.clone(), v.clone()]);
        }

        // 3-way merges across all (i, j) pairs of distinct variants
        for (i, vi) in variants.iter().enumerate() {
            for (j_off, vj) in variants[i + 1..].iter().enumerate() {
                let j = i + 1 + j_off;
                let ci = make_single("ci", vi);
                let cj = make_single("cj", vj);
                let merged = merge_citation_data(&c_base, &[&ci, &cj]);
                assert_eq!(
                    extract_tuples(&merged),
                    vec![base.clone(), vi.clone(), vj.clone()],
                    "3-way merge mismatch for ({i}, {j})"
                );
            }
        }

        // Part B: End-to-end Refresh protocol 2-way and 3-way adjacent field merge over RusqliteBackend
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, title) in [
            ("AAAAAAA1", "Work Alpha"),
            ("BBBBBBB2", "Work Beta"),
            ("CCCCCCC3", "Work Gamma"),
        ] {
            create_item(
                &db,
                json!({ "itemType": "journalArticle", "title": title })
                    .as_object()
                    .unwrap(),
                None,
                CreateItemOptions {
                    key: Some(key.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        let mut state = IntegrationState::new();
        let fmt = MockFormatter;
        let mut word = FakeWord::new();
        let mut ui = ScriptedUi {
            doc_prefs_q: vec![Some(DocPrefsChoice {
                style: "vancouver".into(),
                locale: Some("en-US".into()),
                note_type: Some(1),
                field_type: Some("Field".into()),
                ..Default::default()
            })],
            citation_q: vec![
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("AAAAAAA1".into()),
                        locator: Some("12-14".into()),
                        label: Some("page".into()),
                        prefix: Some("cf. ".into()),
                        suffix: Some(" passim".into()),
                        suppress_author: Some(true),
                        author_only: Some(false),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("BBBBBBB2".into()),
                        locator: Some("3".into()),
                        label: Some("chapter".into()),
                        prefix: Some("see ".into()),
                        suffix: Some(" esp.".into()),
                        suppress_author: Some(false),
                        author_only: Some(true),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("CCCCCCC3".into()),
                        locator: Some("42".into()),
                        label: Some("section".into()),
                        prefix: Some("e.g. ".into()),
                        suffix: Some(" note 2".into()),
                        suppress_author: Some(true),
                        author_only: Some(true),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("AAAAAAA1".into()),
                        locator: Some("99".into()),
                        label: Some("folio".into()),
                        prefix: Some("also ".into()),
                        suffix: Some("!".into()),
                        suppress_author: Some(false),
                        author_only: Some(false),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
            ],
        };

        for _ in 0..3 {
            word.cursor = None;
            word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditCitation");
        }
        assert_eq!(word.fields.len(), 3);

        let lib_uri_base = IntegrationLibrary::new(&db).uri_base;
        let db_uri_a = item_uri(&lib_uri_base, "AAAAAAA1");
        let db_uri_b = item_uri(&lib_uri_base, "BBBBBBB2");
        let db_uri_c = item_uri(&lib_uri_base, "CCCCCCC3");

        let t1: Tuple7 = (
            db_uri_a.clone(),
            Some("12-14".to_owned()),
            Some("page".to_owned()),
            Some("cf. ".to_owned()),
            Some(" passim".to_owned()),
            true,
            false,
        );
        let t2: Tuple7 = (
            db_uri_b,
            Some("3".to_owned()),
            Some("chapter".to_owned()),
            Some("see ".to_owned()),
            Some(" esp.".to_owned()),
            false,
            true,
        );
        let t3: Tuple7 = (
            db_uri_c,
            Some("42".to_owned()),
            Some("section".to_owned()),
            Some("e.g. ".to_owned()),
            Some(" note 2".to_owned()),
            true,
            true,
        );
        let t4: Tuple7 = (
            db_uri_a,
            Some("99".to_owned()),
            Some("folio".to_owned()),
            Some("also ".to_owned()),
            Some("!".to_owned()),
            false,
            false,
        );

        // 2-way adjacent merge: field 0 -> field 1 (field 2 stays independent)
        word.fields[0].adjacent = Some(Value::Bool(true));
        word.run(&mut state, &db, &fmt, Some(&mut ui), "refresh");
        assert_eq!(word.fields.len(), 2);
        let ParsedFieldCode::Item(merged_2way) =
            parse_wire_field_code(&word.fields[0].code).expect("2-way merged code parses")
        else {
            panic!("expected Item");
        };
        assert_eq!(extract_tuples(&merged_2way), vec![t2.clone(), t1.clone()]);

        // Insert 4th citation and execute 3-way adjacent merge across fields 0, 1 -> field 2
        word.cursor = None;
        word.run(&mut state, &db, &fmt, Some(&mut ui), "addEditCitation");
        assert_eq!(word.fields.len(), 3);
        word.fields[0].adjacent = Some(Value::Bool(true));
        word.fields[1].adjacent = Some(Value::Bool(true));
        word.fields[2].adjacent = Some(Value::Bool(false));
        word.run(&mut state, &db, &fmt, Some(&mut ui), "refresh");
        assert_eq!(word.fields.len(), 1);
        let ParsedFieldCode::Item(merged_3way) =
            parse_wire_field_code(&word.fields[0].code).expect("3-way merged code parses")
        else {
            panic!("expected Item");
        };
        assert_eq!(
            extract_tuples(&merged_3way),
            vec![t4, t2, t1, t3],
            "3-way adjacent refresh merge must preserve all 4 distinct tuples in exact order"
        );

        // Adjacent run immediately preceding a dont_update: Some(true) field must NOT merge or delete
        let frozen_code = concat!(
            r#"ITEM CSL_CITATION {"#,
            r#""citationID":"frz00001","#,
            r#""properties":{"formattedCitation":"(1)","plainCitation":"(1)","noteIndex":0,"dontUpdate":true},"#,
            r#""citationItems":[{"id":1,"uris":["http://zotero.org/users/local/znlocal0/items/BBBBBBB2"]}]}"#
        );
        word.fields[0].adjacent = Some(Value::Bool(true));
        word.fields.push(WireField {
            id: "f_guard".to_owned(),
            code: frozen_code.to_owned(),
            text: "(Frozen)".to_owned(),
            note_index: Some(0),
            note_type: Some(0),
            adjacent: Some(Value::Bool(false)),
        });
        word.run(&mut state, &db, &fmt, Some(&mut ui), "refresh");
        assert_eq!(word.fields.len(), 2);
        assert_eq!(word.fields[1].text, "(Frozen)");
    }

    #[test]
    fn proof_integration_cancel_and_cleanup_atomicity_leaves_zero_locks_or_temp_fields() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "Atomic Protocol Paper" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("AAAAAAA1".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let assert_clean = |state: &IntegrationState, word: &FakeWord, phase: &str| {
            assert!(
                !state.in_progress(),
                "{phase}: integration lock must be released"
            );
            assert!(
                state.pending_dialog.is_none(),
                "{phase}: pending dialog must be cleared"
            );
            assert!(
                !word.fields.iter().any(|f| f.code.trim() == "TEMP"),
                "{phase}: zero orphan TEMP fields may remain: {:?}",
                word.fields
            );
        };

        let mut state = IntegrationState::new();
        state.options.dialog_timeout_ms = 500;
        state.options.client_answer_timeout_ms = 300;
        let fmt = MockFormatter;
        let mut word = FakeWord::new();
        word.doc_data = build_prefs_xml(&default_prefs("vancouver", "en-US"), None);

        // Sequence 1: Synchronous UI cancel on new citation -> TEMP field deleted, lock released
        let mut cancel_ui = ScriptedUi {
            doc_prefs_q: Vec::new(),
            citation_q: vec![None],
        };
        word.run(&mut state, &db, &fmt, Some(&mut cancel_ui), "addEditCitation");
        assert!(word.log.iter().any(|c| c == "Field.delete"));
        assert!(word.log.iter().any(|c| c == "Document.cleanup"));
        assert_clean(&state, &word, "sync UI cancel");

        // Sequence 2: HTTP dialog queue cancel -> 503 while open, then Field.delete + cleanup on cancel
        let _ = state.poll_dialogs(2000);
        let mut cmd = state.exec_command("addEditCitation", 2000).unwrap();
        let dlg = loop {
            let ans = word.handle(&cmd.command, &cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 2000).unwrap() {
                StepOutput::ClientCommand(next) => cmd = next,
                StepOutput::WaitingForDialog(d) => break d,
                StepOutput::Completed => panic!("expected Citation dialog"),
            }
        };
        assert_eq!(dlg.kind, DialogKind::Citation);
        assert!(
            word.fields.iter().any(|f| f.code == "TEMP"),
            "TEMP placeholder should exist while dialog is open"
        );
        assert_eq!(
            state.exec_command("refresh", 2000).unwrap_err().0,
            503,
            "concurrent command must be refused with 503 while dialog is active"
        );
        let mut cmd = state
            .answer_dialog(&db, &fmt, &dlg.id, &dlg.secret, None, 2000)
            .unwrap()
            .expect("cancel must return Field.delete command");
        assert_eq!(cmd.command, "Field.delete");
        loop {
            if cmd.command == "Document.complete" {
                break;
            }
            let ans = word.handle(&cmd.command, &cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 2000).unwrap() {
                StepOutput::ClientCommand(next) => cmd = next,
                _ => break,
            }
        }
        assert_clean(&state, &word, "HTTP dialog cancel");

        // Sequence 3: Client error payload mid-transaction -> alert + cleanup + lock release
        let cmd = state.exec_command("addEditCitation", 3000).unwrap();
        let ans = word.handle(&cmd.command, &cmd.arguments);
        let StepOutput::ClientCommand(cmd2) = state.respond(&db, &fmt, None, ans, 3000).unwrap()
        else {
            panic!("expected Document.getDocumentData");
        };
        assert_eq!(cmd2.command, "Document.getDocumentData");
        let StepOutput::ClientCommand(mut err_cmd) = state
            .respond(
                &db,
                &fmt,
                None,
                json!({ "error": "CommunicationError", "message": "Word busy" }),
                3000,
            )
            .unwrap()
        else {
            panic!("expected error alert step");
        };
        assert_eq!(err_cmd.command, "Document.displayAlert");
        loop {
            if err_cmd.command == "Document.complete" {
                break;
            }
            let ans = word.handle(&err_cmd.command, &err_cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 3000).unwrap() {
                StepOutput::ClientCommand(next) => err_cmd = next,
                _ => break,
            }
        }
        assert_clean(&state, &word, "mid-transaction client error");

        // Sequence 4: Stalled dialog expiry frees lock, and re-entering leftover TEMP placeholder cleans it up
        let _ = state.poll_dialogs(4000);
        let mut cmd = state.exec_command("addEditCitation", 4000).unwrap();
        let _stalled_dlg = loop {
            let ans = word.handle(&cmd.command, &cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 4000).unwrap() {
                StepOutput::ClientCommand(next) => cmd = next,
                StepOutput::WaitingForDialog(d) => break d,
                StepOutput::Completed => panic!("expected stalled Citation dialog"),
            }
        };
        assert_eq!(state.exec_command("refresh", 4500).unwrap_err().0, 503);
        state.tick_timeouts(4501);
        assert!(!state.in_progress());
        assert!(state.pending_dialog.is_none());
        assert_eq!(
            state
                .respond(&db, &fmt, None, Value::Null, 4501)
                .unwrap_err()
                .0,
            409
        );
        // Cursor is still inside the leftover TEMP field from the timed-out dialog; cancelling removes it cleanly
        let mut recovery_ui = ScriptedUi {
            doc_prefs_q: Vec::new(),
            citation_q: vec![None],
        };
        word.run(&mut state, &db, &fmt, Some(&mut recovery_ui), "addEditCitation");
        assert_clean(&state, &word, "dialog timeout + TEMP recovery cancel");

        // Sequence 5: Stalled client answer expiry frees lock cleanly
        let _ = state.exec_command("refresh", 5000).unwrap();
        assert_eq!(state.exec_command("refresh", 5300).unwrap_err().0, 503);
        state.tick_timeouts(5301);
        assert_eq!(
            state
                .respond(&db, &fmt, None, Value::Null, 5301)
                .unwrap_err()
                .0,
            409
        );
        assert_clean(&state, &word, "client answer timeout");

        // Sequence 6: UI unavailable during addEditCitation deletes TEMP field and releases lock
        let mut cmd = state.exec_command("addEditCitation", 500_000).unwrap();
        loop {
            if cmd.command == "Document.complete" {
                break;
            }
            let ans = word.handle(&cmd.command, &cmd.arguments);
            match state.respond(&db, &fmt, None, ans, 500_000).unwrap() {
                StepOutput::ClientCommand(next) => cmd = next,
                StepOutput::WaitingForDialog(_) | StepOutput::Completed => break,
            }
        }
        assert_clean(&state, &word, "UI unavailable rollback");

        // Sequence 7: Clean AddEditCitation immediately succeeds after all interleaved failures
        word.cursor = None;
        let mut clean_ui = ScriptedUi {
            doc_prefs_q: Vec::new(),
            citation_q: vec![Some(CitationChoice {
                items: vec![CitationChoiceItem {
                    key: Some("AAAAAAA1".into()),
                    ..Default::default()
                }],
                ..Default::default()
            })],
        };
        word.run(&mut state, &db, &fmt, Some(&mut clean_ui), "addEditCitation");
        assert_clean(&state, &word, "post-recovery clean AddEditCitation");
        assert_eq!(word.fields.len(), 1);
        assert_eq!(word.fields[0].text, "(1)");
        assert!(matches!(
            parse_wire_field_code(&word.fields[0].code),
            Some(ParsedFieldCode::Item(_))
        ));
    }

    #[test]
    fn empty_bibliography_field_is_kept_so_it_can_be_filled_later() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        create_item(
            &db,
            json!({ "itemType": "journalArticle", "title": "First Cited Work" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("ONLY0001".into()),
                ..Default::default()
            },
        )
        .unwrap();
        create_item(
            &db,
            json!({ "itemType": "book", "title": "Uncited Reference" })
                .as_object()
                .unwrap(),
            None,
            CreateItemOptions {
                key: Some("UNCT0001".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let make_doc_with_cite_and_bib = || {
            let mut state = IntegrationState::new();
            let mut word = FakeWord::new();
            let mut ui = ScriptedUi {
                doc_prefs_q: vec![Some(DocPrefsChoice {
                    style: "vancouver".into(),
                    locale: Some("en-US".into()),
                    note_type: Some(1),
                    field_type: Some("Field".into()),
                    ..Default::default()
                })],
                citation_q: vec![Some(CitationChoice {
                    items: vec![CitationChoiceItem {
                        key: Some("ONLY0001".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                })],
            };
            word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
            word.cursor = None;
            word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addBibliography");
            assert_eq!(word.fields.len(), 2);
            (state, word, ui)
        };

        // 1. After deleting the final citation, the placed bibliography field stays as a
        //    placeholder and automatically refills when a citation is added later.
        let (mut state, mut word, mut ui) = make_doc_with_cite_and_bib();
        word.fields
            .retain(|f| !matches!(parse_wire_field_code(&f.code), Some(ParsedFieldCode::Item(_))));
        assert_eq!(word.fields.len(), 1);
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "refresh");
        assert_eq!(word.fields.len(), 1);
        assert!(!word.log.iter().any(|c| c == "Field.delete"));
        assert_eq!(word.fields[0].text, "{Bibliography}");
        assert!(parse_prefs_xml(Some(&word.doc_data)).unwrap().has_bibliography);

        word.cursor = None;
        word.insert_at = Some(0);
        ui.citation_q.push(Some(CitationChoice {
            items: vec![CitationChoiceItem {
                key: Some("UNCT0001".into()),
                ..Default::default()
            }],
            ..Default::default()
        }));
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "addCitation");
        assert_eq!(word.fields.len(), 2);
        assert!(word.fields[1].text.contains("Uncited Reference"));

        // 2. A bibliography placed before any citations exist is also preserved across refresh.
        let mut empty_state = IntegrationState::new();
        let mut empty_word = FakeWord::new();
        let mut empty_ui = ScriptedUi {
            doc_prefs_q: vec![Some(DocPrefsChoice {
                style: "vancouver".into(),
                locale: Some("en-US".into()),
                note_type: Some(1),
                field_type: Some("Field".into()),
                ..Default::default()
            })],
            citation_q: Vec::new(),
        };
        empty_word.run(
            &mut empty_state,
            &db,
            &MockFormatter,
            Some(&mut empty_ui),
            "addBibliography",
        );
        empty_word.cursor = None;
        empty_word.run(
            &mut empty_state,
            &db,
            &MockFormatter,
            Some(&mut empty_ui),
            "refresh",
        );
        assert_eq!(empty_word.fields.len(), 1);
        assert!(!empty_word.log.iter().any(|c| c == "Field.delete"));
        assert_eq!(empty_word.fields[0].text, "{Bibliography}");

        // 3. Hand-edited bibliography prompts first and stays when the user keeps it.
        let (mut state, mut word, mut ui) = make_doc_with_cite_and_bib();
        word.fields
            .retain(|f| !matches!(parse_wire_field_code(&f.code), Some(ParsedFieldCode::Item(_))));
        word.fields[0].text = "My hand-edited reference entry".to_owned();
        word.alert_answer = 1;
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "refresh");
        assert_eq!(word.alerts, [LIST_QUESTION]);
        assert_eq!(word.fields.len(), 1);
        assert_eq!(word.fields[0].text, "My hand-edited reference entry");

        // 4. Bibliography with a deliberately included uncited book stays rendered after citations go.
        let (mut state, mut word, mut ui) = make_doc_with_cite_and_bib();
        word.fields
            .retain(|f| !matches!(parse_wire_field_code(&f.code), Some(ParsedFieldCode::Item(_))));
        let lib = IntegrationLibrary::new(&db);
        let uncited_uri = item_uri(&lib.uri_base, "UNCT0001");
        word.fields[0].code = format!(
            "BIBL {{\"uncited\":[[\"{uncited_uri}\"]],\"omitted\":[],\"custom\":[]}} CSL_BIBLIOGRAPHY"
        );
        word.run(&mut state, &db, &MockFormatter, Some(&mut ui), "refresh");
        assert_eq!(word.fields.len(), 1);
        assert!(!word.log.iter().any(|c| c == "Field.delete"));
        assert!(word.fields[0].text.contains("Uncited Reference"));
        assert!(parse_prefs_xml(Some(&word.doc_data)).unwrap().has_bibliography);
    }

    include!("integration_parity_tests.rs");
}
