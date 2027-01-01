//! Compiles saved/advanced search definitions into parameterised SQL predicates
//! and imports Zotero saved searches.
//!
//! Exact Rust port of `core/src/searches/compile.ts` and `core/src/searches/zotero-import.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::search::fold::fold_search_text;
use crate::search::query::{fts5_escape_trigram, sanitize_query};
use crate::searches::types::{
    ConditionGroup, ConditionNode, MatchMode, Operator, SavedSearchDef, SearchCondition,
    SearchDefinition, SearchOptions, SearchResultLevel, DEFAULT_OPTIONS, MAX_CONDITIONS,
    MAX_VALUE_LEN,
};
use zn_base::error::{CoreError, CoreResult};
use zn_base::schema::canonical_field;
use zn_base::traits::{SqlBackend, SqlValue};

const RAW_SCHEMA_JSON: &str = include_str!("../../../zn-base/schema/schema.json");

const ESC: &str = "ESCAPE '\\'";
const ANY_SKIP: &str = "('key', 'itemType', 'parentItem', 'dateAdded', 'dateModified', 'version', 'linkMode', 'contentType', 'md5', 'mtime')";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledSearch {
    /// Boolean SQL expression over items alias `i`.
    pub sql: String,
    pub params: Vec<SqlValue>,
    pub include_trash: bool,
    /// True when there are no usable conditions (matches nothing).
    pub empty: bool,
}

pub const MAX_GROUP_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledLevelSearch {
    pub result_level: SearchResultLevel,
    pub from_sql: String,
    pub key_expr: String,
    pub where_sql: String,
    pub params: Vec<SqlValue>,
    pub include_trash: bool,
    pub empty: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Creator,
    Year,
    Date,
    Datetime,
    ItemType,
    Tag,
    Collection,
    Note,
    FileType,
    Fulltext,
    Any,
    AnnotationType,
    AnnotationColor,
    AnnotationAuthor,
    AttachmentStorageType,
    AttachmentLastRead,
    Count,
}

#[derive(Debug, Clone)]
pub struct FieldSpec {
    pub kind: FieldKind,
    pub field: String,
    mapped_fields: Vec<String>,
    is_title_with_base: bool,
    year_fallback: bool,
    col: &'static str,
}

impl FieldSpec {
    fn expr(&self, alias: &str) -> String {
        if self.is_title_with_base {
            let mut parts = Vec::with_capacity(1 + self.mapped_fields.len() + 1);
            parts.push(format!("NULLIF({alias}.title, '')"));
            for f in &self.mapped_fields {
                parts.push(json_field(alias, f));
            }
            parts.push("NULL".to_owned());
            return format!("COALESCE({})", parts.join(", "));
        }
        if self.mapped_fields.len() == 1 {
            json_field(alias, &self.mapped_fields[0])
        } else {
            let parts: Vec<String> = self
                .mapped_fields
                .iter()
                .map(|f| json_field(alias, f))
                .collect();
            format!("COALESCE({})", parts.join(", "))
        }
    }
}

#[inline]
fn json_field(alias: &str, field: &str) -> String {
    format!("json_extract({alias}.data, '$.{field}')")
}

#[inline]
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
}

#[inline]
fn is_js_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

const TEXT_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::Contains,
    Operator::DoesNotContain,
    Operator::BeginsWith,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const DATE_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::IsBefore,
    Operator::IsAfter,
    Operator::IsInTheLast,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const YEAR_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::IsBefore,
    Operator::IsAfter,
    Operator::Contains,
    Operator::BeginsWith,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const ITEM_TYPE_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::Contains,
    Operator::DoesNotContain,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const COLLECTION_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const NOTE_OPS: &[Operator] = &[
    Operator::Contains,
    Operator::DoesNotContain,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const FILE_TYPE_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const FULLTEXT_OPS: &[Operator] = &[
    Operator::Contains,
    Operator::DoesNotContain,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const ANNOTATION_TYPE_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const ANNOTATION_COLOR_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::Contains,
    Operator::DoesNotContain,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const ANNOTATION_AUTHOR_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::Contains,
    Operator::DoesNotContain,
    Operator::BeginsWith,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const STORAGE_TYPE_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::IsEmpty,
    Operator::IsNotEmpty,
];
const COUNT_OPS: &[Operator] = &[
    Operator::Is,
    Operator::IsNot,
    Operator::IsGreaterThan,
    Operator::IsLessThan,
];
const TEXT_ON_DATE: &[Operator] = &[
    Operator::Contains,
    Operator::DoesNotContain,
    Operator::BeginsWith,
];

fn ops_for_kind(kind: FieldKind) -> &'static [Operator] {
    match kind {
        FieldKind::Text | FieldKind::Creator | FieldKind::Tag | FieldKind::Any => TEXT_OPS,
        FieldKind::Year => YEAR_OPS,
        FieldKind::Date | FieldKind::Datetime | FieldKind::AttachmentLastRead => DATE_OPS,
        FieldKind::ItemType => ITEM_TYPE_OPS,
        FieldKind::Collection => COLLECTION_OPS,
        FieldKind::Note => NOTE_OPS,
        FieldKind::FileType => FILE_TYPE_OPS,
        FieldKind::Fulltext => FULLTEXT_OPS,
        FieldKind::AnnotationType => ANNOTATION_TYPE_OPS,
        FieldKind::AnnotationColor => ANNOTATION_COLOR_OPS,
        FieldKind::AnnotationAuthor => ANNOTATION_AUTHOR_OPS,
        FieldKind::AttachmentStorageType => STORAGE_TYPE_OPS,
        FieldKind::Count => COUNT_OPS,
    }
}

/// Operators the editor offers for a field kind (the accepted set, not the text-on-date extras).
pub fn operators_for_kind(kind: FieldKind) -> &'static [Operator] {
    ops_for_kind(kind)
}

fn allowed(kind: FieldKind, op: Operator) -> bool {
    ops_for_kind(kind).contains(&op)
        || (matches!(kind, FieldKind::Date | FieldKind::Datetime) && TEXT_ON_DATE.contains(&op))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSchemaSubset {
    item_types: Vec<RawItemTypeSubset>,
    meta: RawMetaSubset,
}

#[derive(Deserialize)]
struct RawItemTypeSubset {
    fields: Vec<RawFieldSubset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFieldSubset {
    field: String,
    #[serde(default)]
    base_field: Option<String>,
}

#[derive(Deserialize)]
struct RawMetaSubset {
    fields: HashMap<String, RawMetaField>,
}

#[derive(Deserialize)]
struct RawMetaField {
    #[serde(rename = "type")]
    field_type: Option<String>,
}

struct SearchSchemaCache {
    base_map: HashMap<String, Vec<String>>,
    date_fields: HashSet<String>,
}

static SEARCH_SCHEMA: OnceLock<SearchSchemaCache> = OnceLock::new();

fn search_schema() -> &'static SearchSchemaCache {
    SEARCH_SCHEMA.get_or_init(|| {
        let raw: RawSchemaSubset =
            serde_json::from_str(RAW_SCHEMA_JSON).expect("embedded schema.json must be valid JSON");
        let mut base_map: HashMap<String, Vec<String>> = HashMap::new();
        for t in &raw.item_types {
            for f in &t.fields {
                let Some(bf) = &f.base_field else {
                    continue;
                };
                let list = base_map.entry(bf.clone()).or_default();
                if !list.contains(&f.field) {
                    list.push(f.field.clone());
                }
            }
        }
        let mut date_fields: HashSet<String> = raw
            .meta
            .fields
            .into_iter()
            .filter(|(_, v)| v.field_type.as_deref() == Some("date"))
            .map(|(k, _)| k)
            .collect();
        for (base, fields) in &base_map {
            if date_fields.contains(base) {
                for f in fields {
                    date_fields.insert(f.clone());
                }
            }
        }
        SearchSchemaCache {
            base_map,
            date_fields,
        }
    })
}

fn simple_spec(kind: FieldKind, field: &str) -> FieldSpec {
    FieldSpec {
        kind,
        field: field.to_owned(),
        mapped_fields: Vec::new(),
        is_title_with_base: false,
        year_fallback: false,
        col: "",
    }
}

pub fn resolve_field(name: &str) -> CoreResult<FieldSpec> {
    let n = js_trim(name);
    let schema = search_schema();
    match n.to_ascii_lowercase().as_str() {
        "title" => {
            let mapped = schema.base_map.get("title").cloned().unwrap_or_default();
            return Ok(FieldSpec {
                kind: FieldKind::Text,
                field: "title".to_owned(),
                mapped_fields: mapped,
                is_title_with_base: true,
                year_fallback: false,
                col: "",
            });
        }
        "creator" => return Ok(simple_spec(FieldKind::Creator, "creator")),
        "year" => return Ok(simple_spec(FieldKind::Year, "year")),
        "date" => {
            return Ok(FieldSpec {
                kind: FieldKind::Date,
                field: "date".to_owned(),
                mapped_fields: vec!["date".to_owned()],
                is_title_with_base: false,
                year_fallback: true,
                col: "",
            });
        }
        "dateadded" => {
            return Ok(FieldSpec {
                kind: FieldKind::Datetime,
                field: "dateAdded".to_owned(),
                mapped_fields: Vec::new(),
                is_title_with_base: false,
                year_fallback: false,
                col: "date_added",
            });
        }
        "datemodified" => {
            return Ok(FieldSpec {
                kind: FieldKind::Datetime,
                field: "dateModified".to_owned(),
                mapped_fields: Vec::new(),
                is_title_with_base: false,
                year_fallback: false,
                col: "date_modified",
            });
        }
        "itemtype" => return Ok(simple_spec(FieldKind::ItemType, "itemType")),
        "tag" => return Ok(simple_spec(FieldKind::Tag, "tag")),
        "collection" => return Ok(simple_spec(FieldKind::Collection, "collection")),
        "note" => return Ok(simple_spec(FieldKind::Note, "note")),
        "attachmentfiletype" => return Ok(simple_spec(FieldKind::FileType, "attachmentFileType")),
        "fulltextcontent" => return Ok(simple_spec(FieldKind::Fulltext, "fulltextContent")),
        "anyfield" => return Ok(simple_spec(FieldKind::Any, "anyField")),
        "annotationtype" => return Ok(simple_spec(FieldKind::AnnotationType, "annotationType")),
        "annotationcolor" => return Ok(simple_spec(FieldKind::AnnotationColor, "annotationColor")),
        "annotationauthor" => return Ok(simple_spec(FieldKind::AnnotationAuthor, "annotationAuthor")),
        "attachmentstoragetype" => {
            return Ok(simple_spec(
                FieldKind::AttachmentStorageType,
                "attachmentStorageType",
            ));
        }
        "attachmentlastread" => {
            return Ok(simple_spec(
                FieldKind::AttachmentLastRead,
                "attachmentLastRead",
            ));
        }
        "annotationcount" => return Ok(simple_spec(FieldKind::Count, "annotationCount")),
        "attachmentcount" => return Ok(simple_spec(FieldKind::Count, "attachmentCount")),
        "notecount" => return Ok(simple_spec(FieldKind::Count, "noteCount")),
        "tagcount" => return Ok(simple_spec(FieldKind::Count, "tagCount")),
        _ => {}
    }

    let field = canonical_field(n)
        .filter(|f| {
            let mut bytes = f.bytes();
            bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
                && bytes.all(|b| b.is_ascii_alphanumeric())
        })
        .ok_or_else(|| CoreError::http(400, format!("unknown search field: {n}")))?;

    let mut mapped = vec![field.to_owned()];
    if let Some(extra) = schema.base_map.get(field) {
        mapped.extend(extra.iter().cloned());
    }
    let kind = if field.ends_with("Date") || schema.date_fields.contains(field) {
        FieldKind::Date
    } else {
        FieldKind::Text
    };
    Ok(FieldSpec {
        kind,
        field: field.to_owned(),
        mapped_fields: mapped,
        is_title_with_base: false,
        year_fallback: false,
        col: "",
    })
}

/// Operators accepted for a field (for UIs and validation).
pub fn operators_for(field: &str) -> CoreResult<&'static [Operator]> {
    Ok(ops_for_kind(resolve_field(field)?.kind))
}

// ---------------------------------------------------------------- validation

pub fn normalize_options(input: &Value) -> CoreResult<SearchOptions> {
    let Some(o) = input.as_object() else {
        return Ok(DEFAULT_OPTIONS);
    };
    let match_mode = match o.get("match") {
        None => MatchMode::All,
        Some(Value::String(s)) if s == "all" => MatchMode::All,
        Some(Value::String(s)) if s == "any" => MatchMode::Any,
        Some(_) => return Err(CoreError::http(400, "options.match must be 'all' or 'any'")),
    };
    let get_bool = |key: &str, default: bool| -> bool {
        match o.get(key) {
            None => default,
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64() == Some(1) || n.as_f64() == Some(1.0),
            Some(Value::String(s)) => s == "true",
            _ => false,
        }
    };
    Ok(SearchOptions {
        match_mode,
        include_parents_and_children: get_bool(
            "includeParentsAndChildren",
            DEFAULT_OPTIONS.include_parents_and_children,
        ),
        search_subcollections: get_bool(
            "searchSubcollections",
            DEFAULT_OPTIONS.search_subcollections,
        ),
        top_level_only: get_bool("topLevelOnly", DEFAULT_OPTIONS.top_level_only),
        include_trash: get_bool("includeTrash", DEFAULT_OPTIONS.include_trash),
    })
}

pub fn normalize_conditions(input: &Value) -> CoreResult<Vec<SearchCondition>> {
    if input.is_null() {
        return Ok(Vec::new());
    }
    let Some(arr) = input.as_array() else {
        return Err(CoreError::http(400, "conditions must be an array"));
    };
    if arr.len() > MAX_CONDITIONS {
        return Err(CoreError::http(
            400,
            format!("at most {MAX_CONDITIONS} conditions"),
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (idx, c) in arr.iter().enumerate() {
        let num = idx + 1;
        let Some(obj) = c.as_object() else {
            return Err(CoreError::http(
                400,
                format!("condition {num} must be an object"),
            ));
        };
        let field = match obj.get("field") {
            Some(Value::String(s)) if !js_trim(s).is_empty() => s.as_str(),
            _ => {
                return Err(CoreError::http(
                    400,
                    format!("condition {num}: field is required"),
                ));
            }
        };
        let op_str = obj.get("operator").and_then(Value::as_str).ok_or_else(|| {
            let disp = obj
                .get("operator")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| "undefined".to_owned());
            CoreError::http(400, format!("condition {num}: invalid operator {disp}"))
        })?;
        let op = Operator::parse(op_str).ok_or_else(|| {
            CoreError::http(400, format!("condition {num}: invalid operator {op_str}"))
        })?;
        let raw_val = match obj.get("value") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            Some(_) => {
                return Err(CoreError::http(
                    400,
                    format!("condition {num}: value must be a string"),
                ));
            }
        };
        let v = js_trim(&raw_val).to_owned();
        if v.chars().count() > MAX_VALUE_LEN {
            return Err(CoreError::http(
                400,
                format!("condition {num}: value too long"),
            ));
        }
        let spec = resolve_field(field)?;
        if !allowed(spec.kind, op) {
            return Err(CoreError::http(
                400,
                format!(
                    "condition {num}: operator {} is not valid for {}",
                    op.as_str(),
                    spec.field
                ),
            ));
        }
        out.push(SearchCondition {
            field: spec.field,
            operator: op,
            value: v,
        });
    }
    Ok(out)
}

pub fn normalize_search(input: &Value) -> CoreResult<SearchDefinition> {
    let conds = input.get("conditions").unwrap_or(&Value::Null);
    let opts = input.get("options").unwrap_or(&Value::Null);
    Ok(SearchDefinition {
        conditions: normalize_conditions(conds)?,
        options: normalize_options(opts)?,
    })
}

fn normalize_single_condition(obj: &serde_json::Map<String, Value>, label: &str) -> CoreResult<SearchCondition> {
    let field = match obj.get("field") {
        Some(Value::String(s)) if !js_trim(s).is_empty() => s.as_str(),
        _ => {
            return Err(CoreError::http(400, format!("{label}: field is required")));
        }
    };
    let op_str = obj.get("operator").and_then(Value::as_str).ok_or_else(|| {
        let disp = obj
            .get("operator")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_else(|| "undefined".to_owned());
        CoreError::http(400, format!("{label}: invalid operator {disp}"))
    })?;
    let op = Operator::parse(op_str)
        .ok_or_else(|| CoreError::http(400, format!("{label}: invalid operator {op_str}")))?;
    let raw_val = match obj.get("value") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(_) => {
            return Err(CoreError::http(400, format!("{label}: value must be a string")));
        }
    };
    let v = js_trim(&raw_val).to_owned();
    if v.chars().count() > MAX_VALUE_LEN {
        return Err(CoreError::http(400, format!("{label}: value too long")));
    }
    let spec = resolve_field(field)?;
    if !allowed(spec.kind, op) {
        return Err(CoreError::http(
            400,
            format!(
                "{label}: operator {} is not valid for {}",
                op.as_str(),
                spec.field
            ),
        ));
    }
    Ok(SearchCondition {
        field: spec.field,
        operator: op,
        value: v,
    })
}

fn normalize_group_inner(
    input: &Value,
    depth: usize,
    leaf_count: &mut usize,
) -> CoreResult<ConditionGroup> {
    if depth > MAX_GROUP_DEPTH {
        return Err(CoreError::http(
            400,
            format!("condition nesting exceeds maximum depth ({MAX_GROUP_DEPTH})"),
        ));
    }
    let Some(obj) = input.as_object() else {
        return Err(CoreError::http(400, "condition group must be an object"));
    };
    let match_all = match (obj.get("matchAll"), obj.get("match")) {
        (Some(Value::Bool(b)), _) => *b,
        (None, Some(Value::String(s))) if s == "all" => true,
        (None, Some(Value::String(s))) if s == "any" => false,
        (None, None) => true,
        _ => {
            return Err(CoreError::http(
                400,
                "condition group matchAll must be a boolean",
            ));
        }
    };
    let Some(arr) = obj.get("children").and_then(Value::as_array) else {
        return Err(CoreError::http(
            400,
            "condition group children must be an array",
        ));
    };
    let mut children = Vec::with_capacity(arr.len());
    for (idx, child) in arr.iter().enumerate() {
        let Some(cobj) = child.as_object() else {
            return Err(CoreError::http(
                400,
                format!("condition node {} must be an object", idx + 1),
            ));
        };
        let is_group = cobj
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k == "group")
            || (cobj.get("children").is_some() && cobj.get("field").is_none());
        if is_group {
            children.push(ConditionNode::Group(normalize_group_inner(
                child,
                depth + 1,
                leaf_count,
            )?));
        } else {
            *leaf_count += 1;
            if *leaf_count > MAX_CONDITIONS {
                return Err(CoreError::http(
                    400,
                    format!("at most {MAX_CONDITIONS} conditions"),
                ));
            }
            let cond = normalize_single_condition(cobj, &format!("condition {}", *leaf_count))?;
            children.push(ConditionNode::Leaf(cond));
        }
    }
    Ok(ConditionGroup {
        match_all,
        children,
    })
}

pub fn normalize_condition_group(input: &Value) -> CoreResult<ConditionGroup> {
    let mut leaf_count = 0usize;
    normalize_group_inner(input, 0, &mut leaf_count)
}

// ---------------------------------------------------------------- value helpers

pub fn like_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn lookup_month(name: &str) -> Option<u32> {
    if name.len() < 3 || !name.is_ascii() {
        return None;
    }
    let prefix = name[..3].to_ascii_lowercase();
    MONTHS
        .iter()
        .position(|&m| m == prefix)
        .map(|i| (i + 1) as u32)
}

fn take_digits(s: &str, max: usize) -> (&str, &str) {
    let mut count = 0usize;
    let bytes = s.as_bytes();
    while count < bytes.len() && count < max && bytes[count].is_ascii_digit() {
        count += 1;
    }
    (&s[..count], &s[count..])
}

fn take_ascii_alpha(s: &str) -> (&str, &str) {
    let mut count = 0usize;
    let bytes = s.as_bytes();
    while count < bytes.len() && bytes[count].is_ascii_alphabetic() {
        count += 1;
    }
    (&s[..count], &s[count..])
}

fn skip_js_ws(s: &str) -> (usize, &str) {
    let mut byte_idx = 0usize;
    let mut count = 0usize;
    for c in s.chars() {
        if !is_js_ws(c) {
            break;
        }
        byte_idx += c.len_utf8();
        count += 1;
    }
    (count, &s[byte_idx..])
}

/// `"2020"`, `"2020-05"`, `"2020-05-01"`, `"May 2020"`, `"1 May 2020"`, `"May 1, 2020"` -> ISO prefix (`YYYY[-MM[-DD]]`).
pub fn parse_date_value(v: &str) -> CoreResult<String> {
    let s = js_trim(v);
    let bad = || CoreError::http(400, format!("invalid date: {v}"));

    let mut y: Option<u32> = None;
    let mut m: Option<u32> = None;
    let mut d: Option<u32> = None;

    // Pattern 1: ^(\d{4})(?:[-/.](\d{1,2})(?:[-/.](\d{1,2}))?)?(?:[T ].*)?$
    if s.len() >= 4 && s.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        let yr: u32 = s[..4].parse().map_err(|_| bad())?;
        let mut rest = &s[4..];
        let mut ok = true;
        if let Some(after_sep) = rest.strip_prefix(['-', '/', '.']) {
            let (m_str, r2) = take_digits(after_sep, 2);
            if m_str.is_empty() {
                ok = false;
            } else {
                m = Some(m_str.parse().map_err(|_| bad())?);
                rest = r2;
                if let Some(after_sep2) = rest.strip_prefix(['-', '/', '.']) {
                    let (d_str, r3) = take_digits(after_sep2, 2);
                    if d_str.is_empty() {
                        ok = false;
                    } else {
                        d = Some(d_str.parse().map_err(|_| bad())?);
                        rest = r3;
                    }
                }
            }
        }
        if ok && (rest.is_empty() || rest.starts_with(['T', ' '])) {
            y = Some(yr);
        } else {
            m = None;
            d = None;
        }
    }

    if y.is_none() {
        // Pattern 2: ^([A-Za-z]+)\.?\s+(\d{1,2}),?\s+(\d{4})$
        // Pattern 4: ^([A-Za-z]+)\.?,?\s+(\d{4})$
        let (alpha, rest0) = take_ascii_alpha(s);
        if !alpha.is_empty() {
            let rest1 = rest0.strip_prefix('.').unwrap_or(rest0);
            let (ws1, rest2) = skip_js_ws(rest1);
            if ws1 > 0 {
                let (d_str, rest3) = take_digits(rest2, 2);
                if !d_str.is_empty() && !rest3.is_empty() {
                    let rest4 = rest3.strip_prefix(',').unwrap_or(rest3);
                    let (ws2, rest5) = skip_js_ws(rest4);
                    if ws2 > 0 && rest5.len() == 4 && rest5.bytes().all(|b| b.is_ascii_digit()) {
                        m = Some(lookup_month(alpha).ok_or_else(bad)?);
                        d = Some(d_str.parse().map_err(|_| bad())?);
                        y = Some(rest5.parse().map_err(|_| bad())?);
                    }
                }
            }
            if y.is_none() {
                let rest1 = rest0.strip_prefix('.').unwrap_or(rest0);
                let rest1b = rest1.strip_prefix(',').unwrap_or(rest1);
                let (ws1, rest2) = skip_js_ws(rest1b);
                if ws1 > 0 && rest2.len() == 4 && rest2.bytes().all(|b| b.is_ascii_digit()) {
                    m = Some(lookup_month(alpha).ok_or_else(bad)?);
                    d = None;
                    y = Some(rest2.parse().map_err(|_| bad())?);
                }
            }
        } else {
            // Pattern 3: ^(\d{1,2})\s+([A-Za-z]+)\.?,?\s+(\d{4})$
            let (d_str, rest0) = take_digits(s, 2);
            if !d_str.is_empty() {
                let (ws1, rest1) = skip_js_ws(rest0);
                if ws1 > 0 {
                    let (alpha, rest2) = take_ascii_alpha(rest1);
                    if !alpha.is_empty() {
                        let rest3 = rest2.strip_prefix('.').unwrap_or(rest2);
                        let rest4 = rest3.strip_prefix(',').unwrap_or(rest3);
                        let (ws2, rest5) = skip_js_ws(rest4);
                        if ws2 > 0 && rest5.len() == 4 && rest5.bytes().all(|b| b.is_ascii_digit())
                        {
                            d = Some(d_str.parse().map_err(|_| bad())?);
                            m = Some(lookup_month(alpha).ok_or_else(bad)?);
                            y = Some(rest5.parse().map_err(|_| bad())?);
                        }
                    }
                }
            }
        }
    }

    let yr = y.ok_or_else(bad)?;
    if let Some(mo) = m {
        if !(1..=12).contains(&mo) {
            return Err(bad());
        }
    }
    if let Some(dy) = d {
        if !(1..=31).contains(&dy) {
            return Err(bad());
        }
    }

    Ok(match (m, d) {
        (None, _) => format!("{yr:04}"),
        (Some(mo), None) => format!("{yr:04}-{mo:02}"),
        (Some(mo), Some(dy)) => format!("{yr:04}-{mo:02}-{dy:02}"),
    })
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Format Unix epoch milliseconds as `YYYY-MM-DDTHH:MM:SSZ`.
#[cfg(not(target_arch = "wasm32"))]
pub fn format_iso_utc_secs(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// `"<n> <unit>"` -> ISO UTC timestamp `n` units before `now_ms`.
pub fn parse_in_the_last(v: &str, now_ms: i64) -> CoreResult<String> {
    let bad = || {
        CoreError::http(
            400,
            format!("invalid period (expected e.g. \"3 months\"): {v}"),
        )
    };
    let s = js_trim(v);
    let (num_str, rest) = take_digits(s, 4);
    if num_str.is_empty() {
        return Err(bad());
    }
    let n: i64 = num_str.parse().map_err(|_| bad())?;
    let (_, unit_raw) = skip_js_ws(rest);
    let unit = unit_raw.to_ascii_lowercase();
    let unit_base = unit.strip_suffix('s').unwrap_or(&unit);
    if !matches!(unit_base, "day" | "week" | "month" | "year") {
        return Err(bad());
    }

    let secs = now_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);

    let new_days = match unit_base {
        "day" => days - n,
        "week" => days - 7 * n,
        "month" => {
            let total_months = year * 12 + (month as i64 - 1) - n;
            let new_year = total_months.div_euclid(12);
            let new_month = (total_months.rem_euclid(12) + 1) as u32;
            days_from_civil(new_year, new_month, 1) + (day as i64 - 1)
        }
        _ => days_from_civil(year - n, month, 1) + (day as i64 - 1),
    };

    let (y2, m2, d2) = civil_from_days(new_days);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    Ok(format!(
        "{y2:04}-{m2:02}-{d2:02}T{hour:02}:{min:02}:{sec:02}Z"
    ))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn system_now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- predicates

struct Ctx<'a> {
    db: Option<&'a dyn SqlBackend>,
    has_quick_all: bool,
    has_zn_funcs: bool,
    opts: SearchOptions,
    result_level: SearchResultLevel,
    now_ms: i64,
    ps: Vec<SqlValue>,
}

impl<'a> Ctx<'a> {
    fn push_text(&mut self, s: impl Into<String>) -> &'static str {
        self.ps.push(SqlValue::Text(s.into()));
        "?"
    }

    fn push_int(&mut self, n: i64) -> &'static str {
        self.ps.push(SqlValue::Integer(n));
        "?"
    }
}

fn text_match(c: &mut Ctx<'_>, expr: &str, op: Operator, v: &str) -> CoreResult<String> {
    let folded = fold_search_text(v);
    let single = |c: &mut Ctx<'_>, val: &str| -> CoreResult<String> {
        match op {
            Operator::Is => {
                let p = c.push_text(val);
                Ok(format!("{expr} = {p} COLLATE NOCASE"))
            }
            Operator::Contains => {
                let p = c.push_text(format!("%{}%", like_esc(val)));
                Ok(format!("{expr} LIKE {p} {ESC}"))
            }
            Operator::BeginsWith => {
                let p = c.push_text(format!("{}%", like_esc(val)));
                Ok(format!("{expr} LIKE {p} {ESC}"))
            }
            _ => Err(CoreError::http(
                400,
                format!("operator {} is not a text operator", op.as_str()),
            )),
        }
    };
    // Keep pure ASCII queries as a single fast SQL predicate with zero extra branch.
    if folded.as_ref() == v || folded.as_ref().eq_ignore_ascii_case(v) {
        single(c, v)
    } else {
        let raw_sql = single(c, v)?;
        let folded_sql = single(c, folded.as_ref())?;
        Ok(format!("({raw_sql} OR {folded_sql})"))
    }
}

fn is_prefilter_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '+' | '&' | '@' | '#')
}

fn best_prefilter_token(v: &str) -> Option<&str> {
    let mut best: Option<&str> = None;
    let mut best_len = 0usize;
    for tok in v.split(|ch: char| is_js_ws(ch) || ch == ',') {
        if tok.is_empty() || !tok.chars().all(is_prefilter_char) {
            continue;
        }
        let u16_len: usize = tok.chars().map(char::len_utf16).sum();
        if u16_len > best_len {
            best = Some(tok);
            best_len = u16_len;
        }
    }
    best
}

fn json_prefilter(c: &mut Ctx<'_>, a: &str, v: &str) -> String {
    match best_prefilter_token(v) {
        Some(token) => {
            if c.has_quick_all && a == "i" && token.is_ascii() && token.len() >= 3 {
                let p = c.push_text(fts5_escape_trigram(token));
                return format!("i.rowid IN (SELECT rowid FROM quick_all WHERE quick_all MATCH {p}) AND ");
            }
            if c.has_zn_funcs && token.is_ascii() {
                let p = c.push_text(token.to_ascii_lowercase());
                return format!("zn_icontains({a}.data, {p}) AND ");
            }
            let p = c.push_text(format!("%{}%", like_esc(token)));
            format!("{a}.data LIKE {p} {ESC} AND ")
        }
        None => String::new(),
    }
}

fn creator_pred_inner(
    c: &mut Ctx<'_>,
    a: &str,
    op: Operator,
    v: &str,
    with_prefilter: bool,
) -> CoreResult<String> {
    const L: &str = "json_extract(j.value, '$.lastName')";
    const F: &str = "json_extract(j.value, '$.firstName')";
    const N: &str = "json_extract(j.value, '$.name')";
    let fl = format!("trim(COALESCE({F}, '') || ' ' || COALESCE({L}, ''))");
    let lf = format!("trim(COALESCE({L}, '') || ', ' || COALESCE({F}, ''))");
    let mut exprs: Vec<&str> = vec![L, F, N, &fl];
    // "Smith, J" finds Smith, J., Smith, J. K. and Smith, John.
    if v.contains(',') {
        exprs.push(&lf);
    }
    let pre = if with_prefilter {
        json_prefilter(c, a, v)
    } else {
        String::new()
    };
    let mut parts = Vec::with_capacity(exprs.len());
    for e in exprs {
        parts.push(text_match(c, e, op, v)?);
    }
    Ok(format!(
        "({pre}EXISTS (SELECT 1 FROM json_each({a}.data, '$.creators') j WHERE {}))",
        parts.join(" OR ")
    ))
}

fn creator_pred(c: &mut Ctx<'_>, a: &str, op: Operator, v: &str) -> CoreResult<String> {
    creator_pred_inner(c, a, op, v, true)
}

fn is_valid_year_str(v: &str) -> bool {
    let s = v.strip_prefix('-').unwrap_or(v);
    (1..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

fn year_pred(c: &mut Ctx<'_>, a: &str, op: Operator, v: &str) -> CoreResult<String> {
    if op == Operator::Contains {
        let p = c.push_text(format!("%{}%", like_esc(v)));
        return Ok(format!("CAST({a}.year AS TEXT) LIKE {p} {ESC}"));
    }
    if op == Operator::BeginsWith {
        let p = c.push_text(format!("{}%", like_esc(v)));
        return Ok(format!("CAST({a}.year AS TEXT) LIKE {p} {ESC}"));
    }
    if !is_valid_year_str(v) {
        return Err(CoreError::http(400, format!("year must be a number: {v}")));
    }
    let sym = match op {
        Operator::Is => "=",
        Operator::IsBefore => "<",
        _ => ">",
    };
    let n: i64 = v
        .parse()
        .map_err(|_| CoreError::http(400, format!("year must be a number: {v}")))?;
    let p = c.push_int(n);
    Ok(format!("{a}.year {sym} {p}"))
}

fn norm_date(c: &Ctx<'_>, raw: &str, year_expr: Option<&str>) -> String {
    if c.has_zn_funcs {
        return match year_expr {
            Some(ye) => format!("zn_iso_date_fb({raw}, {ye})"),
            None => format!("zn_iso_date({raw})"),
        };
    }
    let tail = match year_expr {
        Some(ye) => format!("CAST({ye} AS TEXT)"),
        None => format!("CASE WHEN {raw} GLOB '[0-9][0-9][0-9][0-9]' THEN {raw} END"),
    };
    format!(
        "CASE WHEN {raw} GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]*' THEN substr({raw}, 1, 10) WHEN {raw} GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]*' THEN substr({raw}, 1, 7) ELSE {tail} END"
    )
}

fn date_compare(c: &mut Ctx<'_>, norm: &str, sym: &str, v: &str) -> String {
    let len = v.len();
    let p = c.push_text(v);
    format!(
        "(SELECT CASE WHEN n IS NULL THEN NULL ELSE substr(n, 1, min(length(n), {len})) {sym} substr({p}, 1, min(length(n), {len})) END FROM (SELECT {norm} AS n))"
    )
}

/// Dates typed as words ("May 1, 2020") reach [`norm_date`] only as their year. Adds those whose
/// full form passes `hit` to `own`, so "is" and "is in the last" still find them.
fn or_written_dates(
    c: &mut Ctx<'_>,
    a: &str,
    spec: &FieldSpec,
    own: String,
    hit: impl Fn(&str) -> bool,
) -> CoreResult<String> {
    let Some(db) = c.db.filter(|_| spec.year_fallback) else {
        return Ok(own);
    };
    let rows = db.query_rows(
        &format!(
            "SELECT DISTINCT d FROM (SELECT {} AS d FROM items) WHERE d <> '' AND d NOT GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]*'",
            spec.expr("items")
        ),
        &[],
    )?;
    let hits: Vec<&str> = rows
        .iter()
        .filter_map(|r| r.get_str("d"))
        .filter(|raw| parse_date_value(raw).is_ok_and(|date| hit(&date)))
        .collect();
    if hits.is_empty() {
        return Ok(own);
    }
    let p = c.push_text(serde_json::to_string(&hits)?);
    Ok(format!(
        "({own} OR {} IN (SELECT value FROM json_each({p})))",
        spec.expr(a)
    ))
}

fn date_pred(
    c: &mut Ctx<'_>,
    a: &str,
    spec: &FieldSpec,
    op: Operator,
    v: &str,
) -> CoreResult<String> {
    let norm = if spec.kind == FieldKind::Datetime {
        format!("{a}.{}", spec.col)
    } else {
        let year_expr = if spec.year_fallback {
            Some(format!("{a}.year"))
        } else {
            None
        };
        norm_date(c, &spec.expr(a), year_expr.as_deref())
    };
    if op == Operator::IsInTheLast {
        let cutoff = parse_in_the_last(v, c.now_ms)?;
        if spec.kind == FieldKind::Datetime {
            let p = c.push_text(cutoff);
            return Ok(format!("{a}.{} >= {p}", spec.col));
        }
        // A date without a month or day counts from its first day, so "2026" is not within
        // the last week only because this year is.
        let day = &cutoff[..10];
        let p = c.push_text(day);
        let own = format!("substr({norm} || '-01-01', 1, 10) >= {p}");
        return or_written_dates(c, a, spec, own, |date| {
            format!("{date}-01-01").get(..10).is_some_and(|d| d >= day)
        });
    }
    let parsed = parse_date_value(v)?;
    if op == Operator::Is {
        // A stored date less precise than the query is not that date.
        let len = parsed.len();
        let p = c.push_text(parsed.as_str());
        let own = format!("substr({norm}, 1, {len}) = {p}");
        if len == 4 {
            return Ok(own);
        }
        return or_written_dates(c, a, spec, own, |date| date.starts_with(&parsed));
    }
    let sym = if op == Operator::IsBefore { "<" } else { ">" };
    Ok(date_compare(c, &norm, sym, &parsed))
}

fn tag_pred(c: &mut Ctx<'_>, a: &str, op: Operator, v: &str) -> CoreResult<String> {
    let m = text_match(c, "t.tag", op, v)?;
    Ok(format!(
        "EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = {a}.key AND {m})"
    ))
}

fn any_field_pred(c: &mut Ctx<'_>, a: &str, op: Operator, v: &str) -> CoreResult<String> {
    let field_match_fast = op == Operator::Contains
        && c.has_quick_all
        && a == "i"
        && !v.chars().any(|ch| ch.is_whitespace() || ch == '\0');
    if field_match_fast
        && let Some(token) = best_prefilter_token(v)
        && token.is_ascii()
        && token.len() >= 3
    {
        // `quick_all` already concatenates every non-skipped text field and creator name with
        // single spaces, so a whitespace-free substring cannot match across field boundaries.
        // Fall back to `json_each` only if a stored value contains a NUL byte that truncates LIKE.
        let p_match = c.push_text(fts5_escape_trigram(token));
        let p_like = c.push_text(format!("%{}%", like_esc(v)));
        let field_match = text_match(c, "j.value", op, v)?;
        let fields = format!(
            "EXISTS (SELECT 1 FROM json_each(i.data) j WHERE j.type = 'text' AND j.key NOT IN {ANY_SKIP} AND {field_match})"
        );
        let creators = creator_pred_inner(c, a, op, v, false)?;
        let tags = tag_pred(c, a, op, v)?;
        return Ok(format!(
            "((i.rowid IN (SELECT rowid FROM quick_all WHERE quick_all MATCH {p_match}) AND COALESCE((SELECT CASE WHEN q.b LIKE {p_like} {ESC} THEN 1 WHEN instr(q.b, char(0)) > 0 THEN ({fields} OR {creators}) ELSE 0 END FROM quick_all q WHERE q.rowid = i.rowid), 0)) OR {tags})"
        ));
    }

    let pre = json_prefilter(c, a, v);
    let field_match = text_match(c, "j.value", op, v)?;
    let fields = format!(
        "EXISTS (SELECT 1 FROM json_each({a}.data) j WHERE j.type = 'text' AND j.key NOT IN {ANY_SKIP} AND {field_match})"
    );
    let creators = creator_pred_inner(c, a, op, v, false)?;
    let tags = tag_pred(c, a, op, v)?;
    // Keep `tags` outside any `items.data` prefilter (`quick_all`, `zn_icontains`, or `LIKE`),
    // because `item_tags` can contain tags not mirrored in `items.data`.
    if !pre.is_empty() {
        Ok(format!("(({pre}({fields} OR {creators})) OR {tags})"))
    } else {
        Ok(format!("({fields} OR {creators} OR {tags})"))
    }
}

/// Shared helper for `quick.rs` (`fields` and `everything` modes).
pub fn compile_any_field_contains(v: &str, params: &mut Vec<SqlValue>) -> CoreResult<String> {
    let mut ctx = Ctx {
        db: None,
        has_quick_all: false,
        has_zn_funcs: false,
        opts: DEFAULT_OPTIONS,
        result_level: SearchResultLevel::TopLevelItems,
        now_ms: 0,
        ps: std::mem::take(params),
    };
    let sql = any_field_pred(&mut ctx, "i", Operator::Contains, v)?;
    *params = ctx.ps;
    Ok(sql)
}

fn strip_zotero_lib_prefix(v: &str) -> &str {
    let bytes = v.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 && i < bytes.len() && bytes[i] == b'_' {
        &v[i + 1..]
    } else {
        v
    }
}

fn collection_pred(c: &mut Ctx<'_>, a: &str, v: &str) -> CoreResult<String> {
    let db = c.db.ok_or_else(|| {
        CoreError::InvalidInput("collection predicate requires a database connection".to_owned())
    })?;
    let stripped = strip_zotero_lib_prefix(v);
    let mut roots: Vec<String> = db
        .query_rows(
            "SELECT key FROM collections WHERE key = ?",
            &[SqlValue::Text(stripped.to_owned())],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect();
    if roots.is_empty() {
        roots = db
            .query_rows(
                "SELECT key FROM collections WHERE name = ? COLLATE NOCASE",
                &[SqlValue::Text(v.to_owned())],
            )?
            .into_iter()
            .filter_map(|r| r.get_str("key").map(str::to_owned))
            .collect();
    }
    let keys = if c.opts.search_subcollections && !roots.is_empty() {
        let roots_json = serde_json::to_string(&roots)?;
        db.query_rows(
            "WITH RECURSIVE d(key) AS (
                SELECT value FROM json_each(?) UNION SELECT cc.key FROM collections cc JOIN d ON cc.parent_key = d.key
            ) SELECT key FROM d",
            &[SqlValue::Text(roots_json)],
        )?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect()
    } else {
        roots
    };
    if keys.is_empty() {
        return Ok("0".to_owned());
    }
    let keys_json = serde_json::to_string(&keys)?;
    let p = c.push_text(keys_json);
    Ok(format!(
        "EXISTS (SELECT 1 FROM collection_items ci WHERE ci.item_key = COALESCE({a}.parent_key, {a}.key) AND ci.collection_key IN (SELECT value FROM json_each({p})))"
    ))
}

/// Substring test of one stored note or annotation text.
fn note_text_contains(c: &mut Ctx<'_>, expr: &str, v: &str) -> CoreResult<String> {
    if c.has_zn_funcs && v.is_ascii() && !v.contains('\0') {
        let p = c.push_text(v.to_ascii_lowercase());
        return Ok(format!("zn_icontains({expr}, {p})"));
    }
    text_match(c, expr, Operator::Contains, v)
}

/// "Note contains" for the item `a`: its own note text, its child notes, or the text and
/// comments of its annotations, matched as substrings. Child notes and annotations also match
/// through the word index, which ignores accents and formatting tags. Standalone notes are not
/// in that index.
fn note_pred(c: &mut Ctx<'_>, a: &str, v: &str) -> CoreResult<String> {
    // Each call binds its value, so these must stay in the order the SQL uses them.
    let own = note_text_contains(c, &format!("json_extract({a}.data, '$.note')"), v)?;
    let own = format!("({a}.item_type = 'note' AND {own})");
    if c.opts.top_level_only {
        return Ok(own);
    }
    let (note_live, file_live) = if c.opts.include_trash {
        ("", "")
    } else {
        ("AND n.deleted = 0 ", "AND nf.deleted = 0 ")
    };
    let child = note_text_contains(c, "json_extract(n.data, '$.note')", v)?;
    let text = note_text_contains(c, "json_extract(na.data, '$.text')", v)?;
    let comment = note_text_contains(c, "json_extract(na.data, '$.comment')", v)?;
    // The index drops symbols, which would turn "C++" into the word "c": substring only then.
    let words_only = fold_search_text(v)
        .chars()
        .all(|ch| ch.is_alphanumeric() || ch.is_whitespace() || matches!(ch, '-' | '\''));
    let indexed = if words_only {
        fts_pred_for(c, "notes", v, a)
    } else {
        "0".to_owned()
    };
    Ok(format!(
        "({own} \
         OR {a}.key IN (SELECT n.parent_key FROM items n WHERE n.item_type = 'note' AND n.parent_key IS NOT NULL {note_live}AND {child}) \
         OR {a}.key IN (SELECT COALESCE(nf.parent_key, nf.key) FROM annotations na JOIN items nf ON nf.key = na.attachment_key WHERE ({text} OR {comment}) {file_live}) \
         OR {indexed})"
    ))
}

fn file_type_test(lower: &str) -> Option<&'static str> {
    match lower {
        "pdf" => Some("at.content_type = 'application/pdf'"),
        "image" => Some("at.content_type LIKE 'image/%'"),
        "snapshot" => Some("at.content_type IN ('text/html', 'application/xhtml+xml')"),
        "audio" => Some("at.content_type LIKE 'audio/%'"),
        "video" => Some("at.content_type LIKE 'video/%'"),
        "epub" => Some("at.content_type = 'application/epub+zip'"),
        "document" => Some(
            "(at.content_type IN ('application/msword', 'application/rtf', 'text/plain', 'application/vnd.oasis.opendocument.text') OR at.content_type LIKE 'application/vnd.openxmlformats-officedocument.wordprocessingml%')",
        ),
        _ => None,
    }
}

fn is_mime_pattern(v: &str) -> bool {
    let Some((left, right)) = v.split_once('/') else {
        return false;
    };
    if left.is_empty() || right.is_empty() || right.contains('/') {
        return false;
    }
    left.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
        && right
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'*' | b'-'))
}

fn file_type_pred(c: &mut Ctx<'_>, v: &str) -> CoreResult<String> {
    let lower = v.to_ascii_lowercase();
    let static_test = file_type_test(&lower);
    let is_mime = static_test.is_none() && is_mime_pattern(v);
    if static_test.is_none() && !is_mime {
        return Err(CoreError::http(
            400,
            format!("unknown attachment file type: {v}"),
        ));
    }
    let test1 = match static_test {
        Some(t) => t.to_owned(),
        None => {
            let p = c.push_text(v);
            format!("at.content_type = {p} COLLATE NOCASE")
        }
    };
    let own = format!(
        "(i.item_type = 'attachment' AND EXISTS (SELECT 1 FROM attachments at WHERE at.item_key = i.key AND {test1}))"
    );
    if c.opts.top_level_only {
        return Ok(own);
    }
    let trash = if c.opts.include_trash {
        ""
    } else {
        "AND ch.deleted = 0 "
    };
    let test2 = match static_test {
        Some(t) => t.to_owned(),
        None => {
            let p = c.push_text(v);
            format!("at.content_type = {p} COLLATE NOCASE")
        }
    };
    Ok(format!(
        "({own} OR EXISTS (SELECT 1 FROM items ch JOIN attachments at ON at.item_key = ch.key WHERE ch.parent_key = i.key {trash}AND {test2}))"
    ))
}

const LAST_READ_EXPR: &str = "COALESCE(NULLIF(json_extract(vs.data, '$.lastRead'), ''), NULLIF(json_extract(vs.data, '$.lastOpened'), ''), NULLIF(json_extract(vs.data, '$.updatedAt'), ''))";

fn annotation_json_key(kind: FieldKind) -> &'static str {
    match kind {
        FieldKind::AnnotationType => "$.type",
        FieldKind::AnnotationColor => "$.color",
        FieldKind::AnnotationAuthor => "$.authorName",
        _ => "$.type",
    }
}

fn annotation_field_pred(
    c: &mut Ctx<'_>,
    a: &str,
    kind: FieldKind,
    op: Operator,
    v: &str,
) -> CoreResult<String> {
    let key = annotation_json_key(kind);
    if c.result_level == SearchResultLevel::Annotations {
        let expr = format!("json_extract(an.data, '{key}')");
        return text_match(c, &expr, op, v);
    }
    let expr = format!("json_extract(an.data, '{key}')");
    let m = text_match(c, &expr, op, v)?;
    if c.result_level == SearchResultLevel::Attachments {
        return Ok(format!(
            "EXISTS (SELECT 1 FROM annotations an WHERE an.attachment_key = {a}.key AND {m})"
        ));
    }
    let trash = if c.opts.include_trash {
        ""
    } else {
        "AND att.deleted = 0 "
    };
    Ok(format!(
        "EXISTS (SELECT 1 FROM annotations an JOIN items att ON att.key = an.attachment_key WHERE (att.key = {a}.key OR att.parent_key = {a}.key) {trash}AND {m})"
    ))
}

fn annotation_field_is_empty(c: &Ctx<'_>, a: &str, kind: FieldKind) -> String {
    let key = annotation_json_key(kind);
    if c.result_level == SearchResultLevel::Annotations {
        return format!(
            "(json_extract(an.data, '{key}') IS NULL OR trim(CAST(json_extract(an.data, '{key}') AS TEXT)) = '')"
        );
    }
    if c.result_level == SearchResultLevel::Attachments {
        return format!(
            "NOT EXISTS (SELECT 1 FROM annotations an WHERE an.attachment_key = {a}.key AND trim(COALESCE(CAST(json_extract(an.data, '{key}') AS TEXT), '')) <> '')"
        );
    }
    let trash = if c.opts.include_trash {
        ""
    } else {
        "AND att.deleted = 0 "
    };
    format!(
        "NOT EXISTS (SELECT 1 FROM annotations an JOIN items att ON att.key = an.attachment_key WHERE (att.key = {a}.key OR att.parent_key = {a}.key) {trash}AND trim(COALESCE(CAST(json_extract(an.data, '{key}') AS TEXT), '')) <> '')"
    )
}

fn storage_type_test(v: &str) -> CoreResult<&'static str> {
    match v.to_ascii_lowercase().as_str() {
        "stored" => Ok("at.link_mode IN ('imported_file', 'imported_url')"),
        "linked" => Ok("at.link_mode IN ('linked_file', 'linked_url')"),
        "imported_file" => Ok("at.link_mode = 'imported_file'"),
        "imported_url" => Ok("at.link_mode = 'imported_url'"),
        "linked_file" => Ok("at.link_mode = 'linked_file'"),
        "linked_url" => Ok("at.link_mode = 'linked_url'"),
        _ => Err(CoreError::http(
            400,
            format!("unknown attachment storage type: {v}"),
        )),
    }
}

fn storage_type_pred(c: &Ctx<'_>, a: &str, v: &str) -> CoreResult<String> {
    let test = storage_type_test(v)?;
    match c.result_level {
        SearchResultLevel::Attachments => Ok(format!(
            "EXISTS (SELECT 1 FROM attachments at WHERE at.item_key = {a}.key AND {test})"
        )),
        SearchResultLevel::Annotations => Ok(format!(
            "EXISTS (SELECT 1 FROM attachments at WHERE at.item_key = att.key AND {test})"
        )),
        _ => {
            let trash = if c.opts.include_trash {
                ""
            } else {
                "AND ch.deleted = 0 "
            };
            Ok(format!(
                "EXISTS (SELECT 1 FROM attachments at WHERE (at.item_key = {a}.key OR at.item_key IN (SELECT ch.key FROM items ch WHERE ch.parent_key = {a}.key {trash})) AND {test})"
            ))
        }
    }
}

fn storage_type_is_empty(c: &Ctx<'_>, a: &str) -> String {
    match c.result_level {
        SearchResultLevel::Attachments => {
            format!("NOT EXISTS (SELECT 1 FROM attachments at WHERE at.item_key = {a}.key)")
        }
        SearchResultLevel::Annotations => {
            "NOT EXISTS (SELECT 1 FROM attachments at WHERE at.item_key = att.key)".to_owned()
        }
        _ => {
            let trash = if c.opts.include_trash {
                ""
            } else {
                "AND ch.deleted = 0 "
            };
            format!(
                "NOT EXISTS (SELECT 1 FROM attachments at WHERE at.item_key = {a}.key OR at.item_key IN (SELECT ch.key FROM items ch WHERE ch.parent_key = {a}.key {trash}))"
            )
        }
    }
}

fn attachment_scope_where(c: &Ctx<'_>, alias: &str, a: &str) -> String {
    match c.result_level {
        SearchResultLevel::Attachments => format!("{alias}.attachment_key = {a}.key"),
        SearchResultLevel::Annotations => format!("{alias}.attachment_key = att.key"),
        _ => {
            let trash = if c.opts.include_trash {
                ""
            } else {
                "AND ch.deleted = 0 "
            };
            format!(
                "({alias}.attachment_key = {a}.key OR {alias}.attachment_key IN (SELECT ch.key FROM items ch WHERE ch.parent_key = {a}.key {trash}))"
            )
        }
    }
}

fn last_read_pred(c: &mut Ctx<'_>, a: &str, op: Operator, v: &str) -> CoreResult<String> {
    let scope = attachment_scope_where(c, "vs", a);
    if op == Operator::IsInTheLast {
        let cutoff = parse_in_the_last(v, c.now_ms)?;
        let norm = norm_date(c, LAST_READ_EXPR, None);
        let cmp = date_compare(c, &norm, ">=", &cutoff[..10]);
        return Ok(format!(
            "EXISTS (SELECT 1 FROM view_state vs WHERE {scope} AND {LAST_READ_EXPR} IS NOT NULL AND {cmp})"
        ));
    }
    if TEXT_ON_DATE.contains(&op) {
        let m = text_match(c, LAST_READ_EXPR, op, v)?;
        return Ok(format!(
            "EXISTS (SELECT 1 FROM view_state vs WHERE {scope} AND {LAST_READ_EXPR} IS NOT NULL AND {m})"
        ));
    }
    let sym = match op {
        Operator::Is => "=",
        Operator::IsBefore => "<",
        _ => ">",
    };
    let parsed = parse_date_value(v)?;
    let norm = norm_date(c, LAST_READ_EXPR, None);
    let cmp = date_compare(c, &norm, sym, &parsed);
    Ok(format!(
        "EXISTS (SELECT 1 FROM view_state vs WHERE {scope} AND {LAST_READ_EXPR} IS NOT NULL AND {cmp})"
    ))
}

fn last_read_is_empty(c: &Ctx<'_>, a: &str) -> String {
    let scope = attachment_scope_where(c, "vs", a);
    format!("NOT EXISTS (SELECT 1 FROM view_state vs WHERE {scope} AND {LAST_READ_EXPR} IS NOT NULL)")
}

fn count_expr(c: &Ctx<'_>, field: &str, a: &str) -> CoreResult<String> {
    let trash_ch = if c.opts.include_trash {
        ""
    } else {
        "AND ch.deleted = 0 "
    };
    let trash_att = if c.opts.include_trash {
        ""
    } else {
        "AND att.deleted = 0 "
    };
    match field.to_ascii_lowercase().as_str() {
        "annotationcount" => {
            if c.result_level == SearchResultLevel::Attachments && a == "i" {
                Ok(format!(
                    "(SELECT count(*) FROM annotations an WHERE an.attachment_key = {a}.key)"
                ))
            } else {
                Ok(format!(
                    "(SELECT count(*) FROM annotations an2 JOIN items att2 ON att2.key = an2.attachment_key WHERE (att2.key = {a}.key OR att2.parent_key = {a}.key) {})",
                    trash_att.replace("att.", "att2.")
                ))
            }
        }
        "attachmentcount" => Ok(format!(
            "(SELECT count(*) FROM items ch WHERE ch.parent_key = {a}.key AND ch.item_type = 'attachment' {trash_ch})"
        )),
        "notecount" => Ok(format!(
            "(SELECT count(*) FROM items ch WHERE ch.parent_key = {a}.key AND ch.item_type = 'note' {trash_ch})"
        )),
        "tagcount" => Ok(format!(
            "(SELECT count(*) FROM item_tags t WHERE t.item_key = {a}.key)"
        )),
        _ => Err(CoreError::http(400, format!("unknown count field: {field}"))),
    }
}

fn count_pred(c: &mut Ctx<'_>, spec: &FieldSpec, a: &str, op: Operator, v: &str) -> CoreResult<String> {
    let n: i64 = v
        .parse()
        .ok()
        .filter(|&x| x >= 0)
        .ok_or_else(|| CoreError::http(400, format!("count must be a non-negative integer: {v}")))?;
    let expr = count_expr(c, &spec.field, a)?;
    let sym = match op {
        Operator::Is => "=",
        Operator::IsGreaterThan | Operator::IsAfter => ">",
        Operator::IsLessThan | Operator::IsBefore => "<",
        _ => {
            return Err(CoreError::http(
                400,
                format!("operator {} is not valid for {}", op.as_str(), spec.field),
            ));
        }
    };
    let p = c.push_int(n);
    Ok(format!("{expr} {sym} {p}"))
}

fn is_empty_pred(c: &Ctx<'_>, spec: &FieldSpec, a: &str) -> String {
    match spec.kind {
        FieldKind::Text => {
            let expr = spec.expr(a);
            format!("({expr} IS NULL OR trim(CAST({expr} AS TEXT)) = '')")
        }
        FieldKind::Creator => format!(
            "NOT EXISTS (SELECT 1 FROM json_each({a}.data, '$.creators') j WHERE trim(COALESCE(json_extract(j.value, '$.lastName'), '') || COALESCE(json_extract(j.value, '$.firstName'), '') || COALESCE(json_extract(j.value, '$.name'), '')) <> '')"
        ),
        FieldKind::Year => format!("{a}.year IS NULL"),
        FieldKind::Date => {
            let expr = spec.expr(a);
            format!("({expr} IS NULL OR trim(CAST({expr} AS TEXT)) = '')")
        }
        FieldKind::Datetime => format!("({a}.{} IS NULL OR trim({a}.{}) = '')", spec.col, spec.col),
        FieldKind::ItemType => format!("({a}.item_type IS NULL OR trim({a}.item_type) = '')"),
        FieldKind::Tag => {
            if c.result_level == SearchResultLevel::Annotations {
                format!(
                    "(NOT EXISTS (SELECT 1 FROM json_each(an.data, '$.tags') jt WHERE trim(COALESCE(CASE WHEN json_type(jt.value) = 'text' THEN jt.value ELSE json_extract(jt.value, '$.tag') END, '')) <> '') AND NOT EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = COALESCE(p.key, att.key)))"
                )
            } else {
                format!("NOT EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = {a}.key)")
            }
        }
        FieldKind::Collection => format!(
            "NOT EXISTS (SELECT 1 FROM collection_items ci WHERE ci.item_key = COALESCE({a}.parent_key, {a}.key))"
        ),
        FieldKind::Note => {
            if c.result_level == SearchResultLevel::Notes {
                format!("trim(COALESCE(json_extract({a}.data, '$.note'), '')) = ''")
            } else if c.result_level == SearchResultLevel::Annotations {
                "trim(COALESCE(json_extract(an.data, '$.comment'), '') || COALESCE(json_extract(an.data, '$.text'), '')) = ''".to_owned()
            } else {
                let trash = if c.opts.include_trash {
                    ""
                } else {
                    "AND nt.deleted = 0 "
                };
                format!(
                    "NOT EXISTS (SELECT 1 FROM items nt WHERE nt.parent_key = {a}.key AND nt.item_type = 'note' {trash}AND trim(COALESCE(json_extract(nt.data, '$.note'), '')) <> '')"
                )
            }
        }
        FieldKind::FileType => storage_type_is_empty(c, a),
        FieldKind::Fulltext => {
            let scope = attachment_scope_where(c, "f", a);
            format!(
                "NOT EXISTS (SELECT 1 FROM fulltext f WHERE {scope} AND trim(COALESCE(f.content, '')) <> '')"
            )
        }
        FieldKind::Any => format!(
            "(NOT EXISTS (SELECT 1 FROM json_each({a}.data) j WHERE j.type = 'text' AND j.key NOT IN {ANY_SKIP} AND trim(j.value) <> '') AND NOT EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = {a}.key))"
        ),
        FieldKind::AnnotationType | FieldKind::AnnotationColor | FieldKind::AnnotationAuthor => {
            annotation_field_is_empty(c, a, spec.kind)
        }
        FieldKind::AttachmentStorageType => storage_type_is_empty(c, a),
        FieldKind::AttachmentLastRead => last_read_is_empty(c, a),
        FieldKind::Count => "0".to_owned(),
    }
}

fn positive_op(op: Operator) -> (Operator, bool) {
    match op {
        Operator::IsNot => (Operator::Is, true),
        Operator::DoesNotContain => (Operator::Contains, true),
        Operator::IsNotEmpty => (Operator::IsEmpty, true),
        other => (other, false),
    }
}

fn predicate(
    c: &mut Ctx<'_>,
    spec: &FieldSpec,
    op: Operator,
    v: &str,
    a: &str,
) -> CoreResult<String> {
    if op == Operator::IsEmpty {
        return Ok(is_empty_pred(c, spec, a));
    }
    match spec.kind {
        FieldKind::Text => text_match(c, &spec.expr(a), op, v),
        FieldKind::Creator => creator_pred(c, a, op, v),
        FieldKind::Year => year_pred(c, a, op, v),
        FieldKind::Date | FieldKind::Datetime => {
            if TEXT_ON_DATE.contains(&op) {
                let expr = if spec.kind == FieldKind::Datetime {
                    format!("{a}.{}", spec.col)
                } else {
                    spec.expr(a)
                };
                text_match(c, &expr, op, v)
            } else {
                date_pred(c, a, spec, op, v)
            }
        }
        FieldKind::ItemType => text_match(c, &format!("{a}.item_type"), op, v),
        FieldKind::Tag => {
            if c.result_level == SearchResultLevel::Annotations {
                let m_json = text_match(
                    c,
                    "CASE WHEN json_type(jt.value) = 'text' THEN jt.value ELSE json_extract(jt.value, '$.tag') END",
                    op,
                    v,
                )?;
                let m_tag = text_match(c, "t.tag", op, v)?;
                Ok(format!(
                    "(EXISTS (SELECT 1 FROM json_each(an.data, '$.tags') jt WHERE {m_json}) OR EXISTS (SELECT 1 FROM item_tags t WHERE t.item_key = COALESCE(p.key, att.key) AND {m_tag}))"
                ))
            } else {
                tag_pred(c, a, op, v)
            }
        }
        FieldKind::Collection => collection_pred(c, a, v),
        FieldKind::Any => any_field_pred(c, a, op, v),
        FieldKind::Note => {
            if c.result_level == SearchResultLevel::Notes {
                text_match(c, &format!("json_extract({a}.data, '$.note')"), op, v)
            } else if c.result_level == SearchResultLevel::Annotations {
                let mc = text_match(c, "json_extract(an.data, '$.comment')", op, v)?;
                let mt = text_match(c, "json_extract(an.data, '$.text')", op, v)?;
                Ok(format!("(COALESCE({mc}, 0) OR COALESCE({mt}, 0))"))
            } else {
                note_pred(c, a, v)
            }
        }
        FieldKind::FileType => file_type_pred_for(c, v, a),
        FieldKind::Fulltext => Ok(fts_pred_for(c, "fulltext", v, a)),
        FieldKind::AnnotationType | FieldKind::AnnotationColor | FieldKind::AnnotationAuthor => {
            annotation_field_pred(c, a, spec.kind, op, v)
        }
        FieldKind::AttachmentStorageType => storage_type_pred(c, a, v),
        FieldKind::AttachmentLastRead => last_read_pred(c, a, op, v),
        FieldKind::Count => count_pred(c, spec, a, op, v),
    }
}

fn fts_pred_for(c: &mut Ctx<'_>, column: &str, v: &str, a: &str) -> String {
    let q = sanitize_query(v);
    if q.is_empty() {
        return "0".to_owned();
    }
    let p = c.push_text(format!("{{{column}}} : ({q})"));
    format!("{a}.rowid IN (SELECT rowid FROM search WHERE search MATCH {p})")
}

fn file_type_pred_for(c: &mut Ctx<'_>, v: &str, a: &str) -> CoreResult<String> {
    if a == "i" && c.result_level == SearchResultLevel::TopLevelItems {
        return file_type_pred(c, v);
    }
    let lower = v.to_ascii_lowercase();
    let static_test = file_type_test(&lower);
    let is_mime = static_test.is_none() && is_mime_pattern(v);
    if static_test.is_none() && !is_mime {
        return Err(CoreError::http(
            400,
            format!("unknown attachment file type: {v}"),
        ));
    }
    let test = match static_test {
        Some(t) => t.to_owned(),
        None => {
            let p = c.push_text(v);
            format!("at.content_type = {p} COLLATE NOCASE")
        }
    };
    match c.result_level {
        SearchResultLevel::Attachments => Ok(format!(
            "EXISTS (SELECT 1 FROM attachments at WHERE at.item_key = i.key AND {test})"
        )),
        SearchResultLevel::Annotations => Ok(format!(
            "EXISTS (SELECT 1 FROM attachments at WHERE at.item_key = att.key AND {test})"
        )),
        _ => {
            let trash = if c.opts.include_trash {
                ""
            } else {
                "AND ch.deleted = 0 "
            };
            Ok(format!(
                "EXISTS (SELECT 1 FROM attachments at WHERE (at.item_key = {a}.key OR at.item_key IN (SELECT ch.key FROM items ch WHERE ch.parent_key = {a}.key {trash})) AND {test})"
            ))
        }
    }
}

fn no_lift(kind: FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::Collection
            | FieldKind::Creator
            | FieldKind::Year
            | FieldKind::Note
            | FieldKind::FileType
            | FieldKind::Fulltext
            | FieldKind::AnnotationType
            | FieldKind::AnnotationColor
            | FieldKind::AnnotationAuthor
            | FieldKind::AttachmentStorageType
            | FieldKind::AttachmentLastRead
            | FieldKind::Count
    )
}

fn guaranteed_non_null_pred(kind: FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::Creator
            | FieldKind::Tag
            | FieldKind::Collection
            | FieldKind::Fulltext
            | FieldKind::FileType
            | FieldKind::Any
            | FieldKind::AnnotationType
            | FieldKind::AnnotationColor
            | FieldKind::AnnotationAuthor
            | FieldKind::AttachmentStorageType
            | FieldKind::AttachmentLastRead
            | FieldKind::Count
    )
}

fn is_attachment_scoped_kind(kind: FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::FileType
            | FieldKind::AttachmentStorageType
            | FieldKind::AttachmentLastRead
            | FieldKind::Fulltext
            | FieldKind::AnnotationType
            | FieldKind::AnnotationColor
            | FieldKind::AnnotationAuthor
    )
}

fn is_annotation_scoped_kind(kind: FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::AnnotationType | FieldKind::AnnotationColor | FieldKind::AnnotationAuthor
    )
}

fn predicate_for_level(
    c: &mut Ctx<'_>,
    spec: &FieldSpec,
    op: Operator,
    v: &str,
) -> CoreResult<String> {
    match c.result_level {
        SearchResultLevel::TopLevelItems => predicate(c, spec, op, v, "i"),
        SearchResultLevel::Attachments => {
            if is_attachment_scoped_kind(spec.kind)
                || spec.field.eq_ignore_ascii_case("annotationCount")
            {
                predicate(c, spec, op, v, "i")
            } else if spec.kind == FieldKind::Collection {
                predicate(c, spec, op, v, "i")
            } else {
                // Cross-level: match on parent item `p` when attached, else standalone `i`.
                let on_p = predicate(c, spec, op, v, "p")?;
                let on_i = predicate(c, spec, op, v, "i")?;
                Ok(format!(
                    "((i.parent_key IS NOT NULL AND COALESCE({on_p}, 0)) OR (i.parent_key IS NULL AND COALESCE({on_i}, 0)))"
                ))
            }
        }
        SearchResultLevel::Annotations => {
            if is_annotation_scoped_kind(spec.kind) || spec.kind == FieldKind::Note {
                predicate(c, spec, op, v, "att")
            } else if is_attachment_scoped_kind(spec.kind) {
                predicate(c, spec, op, v, "att")
            } else if spec.kind == FieldKind::Tag {
                predicate(c, spec, op, v, "att")
            } else if spec.kind == FieldKind::Collection {
                predicate(c, spec, op, v, "att")
            } else {
                // Cross-level: filter annotations by parent item `p` (or standalone attachment `att`).
                let on_p = predicate(c, spec, op, v, "p")?;
                let on_att = predicate(c, spec, op, v, "att")?;
                Ok(format!(
                    "((p.key IS NOT NULL AND COALESCE({on_p}, 0)) OR (p.key IS NULL AND COALESCE({on_att}, 0)))"
                ))
            }
        }
        SearchResultLevel::Notes => {
            if spec.kind == FieldKind::Note {
                predicate(c, spec, op, v, "i")
            } else if spec.kind == FieldKind::Collection {
                predicate(c, spec, op, v, "i")
            } else if spec.kind == FieldKind::Tag {
                let on_i = predicate(c, spec, op, v, "i")?;
                let on_p = predicate(c, spec, op, v, "p")?;
                Ok(format!(
                    "(COALESCE({on_i}, 0) OR (i.parent_key IS NOT NULL AND COALESCE({on_p}, 0)))"
                ))
            } else {
                let on_p = predicate(c, spec, op, v, "p")?;
                let on_i = predicate(c, spec, op, v, "i")?;
                Ok(format!(
                    "((i.parent_key IS NOT NULL AND COALESCE({on_p}, 0)) OR (i.parent_key IS NULL AND COALESCE({on_i}, 0)))"
                ))
            }
        }
    }
}

fn condition_is_active(cond: &SearchCondition) -> bool {
    cond.operator.is_valueless() || !js_trim(&cond.value).is_empty()
}

fn condition_clause(c: &mut Ctx<'_>, cond: &SearchCondition) -> CoreResult<String> {
    let spec = resolve_field(&cond.field)?;
    if !allowed(spec.kind, cond.operator) {
        return Err(CoreError::http(
            400,
            format!(
                "operator {} is not valid for {}",
                cond.operator.as_str(),
                spec.field
            ),
        ));
    }
    let trimmed = js_trim(&cond.value);
    let (op, neg) = positive_op(cond.operator);
    let own = predicate_for_level(c, &spec, op, trimmed)?;
    if neg {
        return Ok(format!("NOT COALESCE({own}, 0)"));
    }
    if c.result_level == SearchResultLevel::TopLevelItems
        && c.opts.include_parents_and_children
        && !c.opts.top_level_only
        && !cond.operator.is_valueless()
        && !no_lift(spec.kind)
    {
        let trash = if c.opts.include_trash {
            ""
        } else {
            "AND ch.deleted = 0 "
        };
        let child = predicate(c, &spec, op, trimmed, "ch")?;
        return Ok(format!(
            "(COALESCE({own}, 0) OR i.key IN (SELECT ch.parent_key FROM items ch WHERE ch.parent_key IS NOT NULL AND ch.item_type <> 'annotation' {trash}AND COALESCE({child}, 0)))"
        ));
    }
    // Avoid wrapping already-boolean EXISTS/IN predicates in COALESCE(..., 0), which prevents
    // SQLite from driving queries via FTS5 `quick_all` / `search` rowid IN sets.
    if c.result_level == SearchResultLevel::TopLevelItems
        && !cond.operator.is_valueless()
        && guaranteed_non_null_pred(spec.kind)
    {
        Ok(own)
    } else {
        Ok(format!("COALESCE({own}, 0)"))
    }
}

fn compile_group_clause(
    c: &mut Ctx<'_>,
    group: &ConditionGroup,
    depth: usize,
) -> CoreResult<Option<String>> {
    if depth > MAX_GROUP_DEPTH {
        return Err(CoreError::http(
            400,
            format!("condition nesting exceeds maximum depth ({MAX_GROUP_DEPTH})"),
        ));
    }
    let mut parts = Vec::with_capacity(group.children.len());
    for node in &group.children {
        match node {
            ConditionNode::Leaf(cond) => {
                if !condition_is_active(cond) {
                    continue;
                }
                parts.push(condition_clause(c, cond)?);
            }
            ConditionNode::Group(sub) => {
                if let Some(sub_sql) = compile_group_clause(c, sub, depth + 1)? {
                    parts.push(sub_sql);
                }
            }
        }
    }
    if parts.is_empty() {
        return Ok(None);
    }
    if parts.len() == 1 {
        return Ok(Some(parts.pop().unwrap()));
    }
    let joiner = if group.match_all { " AND " } else { " OR " };
    Ok(Some(format!("({})", parts.join(joiner))))
}

fn compile_search_inner(
    db: &dyn SqlBackend,
    def: &SearchDefinition,
    now_ms: i64,
    has_zn_funcs_override: Option<bool>,
) -> CoreResult<CompiledSearch> {
    let val = serde_json::to_value(def)?;
    let normalized = normalize_search(&val)?;
    let conditions: Vec<SearchCondition> = normalized
        .conditions
        .into_iter()
        .filter(condition_is_active)
        .collect();
    if conditions.is_empty() {
        return Ok(CompiledSearch {
            sql: "0".to_owned(),
            params: Vec::new(),
            include_trash: normalized.options.include_trash,
            empty: true,
        });
    }
    let has_quick_all = zn_db::migrations::has_quick_all(db).unwrap_or(false);
    let has_zn_funcs = has_zn_funcs_override
        .unwrap_or_else(|| db.query_rows("SELECT zn_icontains('', '')", &[]).is_ok());
    let mut c = Ctx {
        db: Some(db),
        has_quick_all,
        has_zn_funcs,
        opts: normalized.options,
        result_level: SearchResultLevel::TopLevelItems,
        now_ms,
        ps: Vec::new(),
    };
    let mut clauses = Vec::with_capacity(conditions.len());
    for cond in &conditions {
        clauses.push(condition_clause(&mut c, cond)?);
    }
    let joiner = if c.opts.match_mode == MatchMode::Any {
        " OR "
    } else {
        " AND "
    };
    Ok(CompiledSearch {
        sql: format!("({})", clauses.join(joiner)),
        params: c.ps,
        include_trash: c.opts.include_trash,
        empty: false,
    })
}

/// Compile a single condition into a standalone SQL boolean expression over `items i`,
/// using pre-probed database capability flags.
pub fn compile_condition_clause_with(
    db: &dyn SqlBackend,
    cond: &SearchCondition,
    opts: SearchOptions,
    now_ms: i64,
    has_quick_all: bool,
    has_zn_funcs: bool,
) -> CoreResult<(String, Vec<SqlValue>)> {
    let mut c = Ctx {
        db: Some(db),
        has_quick_all,
        has_zn_funcs,
        opts,
        result_level: SearchResultLevel::TopLevelItems,
        now_ms,
        ps: Vec::new(),
    };
    let sql = condition_clause(&mut c, cond)?;
    Ok((sql, c.ps))
}

/// Compile a single condition into a standalone SQL boolean expression over `items i`.
pub fn compile_condition_clause(
    db: &dyn SqlBackend,
    cond: &SearchCondition,
    opts: SearchOptions,
    now_ms: i64,
) -> CoreResult<(String, Vec<SqlValue>)> {
    let has_quick_all = zn_db::migrations::has_quick_all(db).unwrap_or(false);
    let has_zn_funcs = db.query_rows("SELECT zn_icontains('', '')", &[]).is_ok();
    compile_condition_clause_with(db, cond, opts, now_ms, has_quick_all, has_zn_funcs)
}

/// Compile a `SavedSearchDef` (including nested `condition_tree`) over `items i`.
pub fn compile_saved_search_def(
    db: &dyn SqlBackend,
    def: &SavedSearchDef,
    now_ms: i64,
) -> CoreResult<CompiledSearch> {
    let tree = def.effective_tree();
    if tree.count_leaves() > MAX_CONDITIONS {
        return Err(CoreError::http(
            400,
            format!("at most {MAX_CONDITIONS} conditions"),
        ));
    }
    let has_quick_all = zn_db::migrations::has_quick_all(db).unwrap_or(false);
    let has_zn_funcs = db.query_rows("SELECT zn_icontains('', '')", &[]).is_ok();
    let mut c = Ctx {
        db: Some(db),
        has_quick_all,
        has_zn_funcs,
        opts: def.options,
        result_level: SearchResultLevel::TopLevelItems,
        now_ms,
        ps: Vec::new(),
    };
    let Some(sql) = compile_group_clause(&mut c, &tree, 0)? else {
        return Ok(CompiledSearch {
            sql: "0".to_owned(),
            params: Vec::new(),
            include_trash: def.options.include_trash,
            empty: true,
        });
    };
    Ok(CompiledSearch {
        sql,
        params: c.ps,
        include_trash: c.opts.include_trash,
        empty: false,
    })
}

/// Compile a `SavedSearchDef` for its requested [`SearchResultLevel`] (`TopLevelItems`,
/// `Attachments`, `Annotations`, or `Notes`) with cross-level condition mapping.
pub fn compile_search_for_level(
    db: &dyn SqlBackend,
    def: &SavedSearchDef,
    now_ms: i64,
) -> CoreResult<CompiledLevelSearch> {
    let tree = def.effective_tree();
    if tree.count_leaves() > MAX_CONDITIONS {
        return Err(CoreError::http(
            400,
            format!("at most {MAX_CONDITIONS} conditions"),
        ));
    }
    let (from_sql, key_expr, base_where) = match def.result_level {
        SearchResultLevel::TopLevelItems => {
            let trash = if def.options.include_trash {
                ""
            } else {
                " AND i.deleted = 0"
            };
            (
                "items i".to_owned(),
                "i.key".to_owned(),
                format!("i.parent_key IS NULL AND i.item_type <> 'annotation'{trash}"),
            )
        }
        SearchResultLevel::Attachments => {
            let trash = if def.options.include_trash {
                ""
            } else {
                " AND i.deleted = 0"
            };
            (
                "items i LEFT JOIN items p ON p.key = i.parent_key".to_owned(),
                "i.key".to_owned(),
                format!("i.item_type = 'attachment'{trash}"),
            )
        }
        SearchResultLevel::Annotations => {
            let trash = if def.options.include_trash {
                "1".to_owned()
            } else {
                "att.deleted = 0 AND (p.key IS NULL OR p.deleted = 0)".to_owned()
            };
            (
                "annotations an JOIN items att ON att.key = an.attachment_key LEFT JOIN items p ON p.key = att.parent_key".to_owned(),
                "an.key".to_owned(),
                trash,
            )
        }
        SearchResultLevel::Notes => {
            let trash = if def.options.include_trash {
                ""
            } else {
                " AND i.deleted = 0"
            };
            (
                "items i LEFT JOIN items p ON p.key = i.parent_key".to_owned(),
                "i.key".to_owned(),
                format!("i.item_type = 'note'{trash}"),
            )
        }
    };

    let has_quick_all = zn_db::migrations::has_quick_all(db).unwrap_or(false);
    let has_zn_funcs = db.query_rows("SELECT zn_icontains('', '')", &[]).is_ok();
    let mut c = Ctx {
        db: Some(db),
        has_quick_all,
        has_zn_funcs,
        opts: def.options,
        result_level: def.result_level,
        now_ms,
        ps: Vec::new(),
    };
    let Some(cond_sql) = compile_group_clause(&mut c, &tree, 0)? else {
        return Ok(CompiledLevelSearch {
            result_level: def.result_level,
            from_sql,
            key_expr,
            where_sql: format!("({base_where}) AND 0"),
            params: Vec::new(),
            include_trash: def.options.include_trash,
            empty: true,
        });
    };
    Ok(CompiledLevelSearch {
        result_level: def.result_level,
        from_sql,
        key_expr,
        where_sql: format!("({base_where}) AND ({cond_sql})"),
        params: c.ps,
        include_trash: c.opts.include_trash,
        empty: false,
    })
}

/// Executes a `SavedSearchDef` for its requested [`SearchResultLevel`] and returns matching keys.
pub fn execute_search_keys(
    db: &dyn SqlBackend,
    def: &SavedSearchDef,
    now_ms: i64,
) -> CoreResult<Vec<String>> {
    let compiled = compile_search_for_level(db, def, now_ms)?;
    if compiled.empty {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {key} AS key FROM {from} WHERE {wh} ORDER BY key",
        key = compiled.key_expr,
        from = compiled.from_sql,
        wh = compiled.where_sql,
    );
    Ok(db
        .query_rows(&sql, &compiled.params)?
        .into_iter()
        .filter_map(|r| r.get_str("key").map(str::to_owned))
        .collect())
}

/// Compile a `SearchDefinition` at explicit UTC timestamp `now_ms` (wasm32-safe).
pub fn compile_search(
    db: &dyn SqlBackend,
    def: &SearchDefinition,
    now_ms: i64,
) -> CoreResult<CompiledSearch> {
    compile_search_inner(db, def, now_ms, None)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn compile_search_now(
    db: &dyn SqlBackend,
    def: &SearchDefinition,
) -> CoreResult<CompiledSearch> {
    compile_search(db, def, system_now_ms())
}

// ---------------------------------------------------------------- Zotero saved-search import

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoteroRawCondition {
    pub condition: String,
    pub operator: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoteroSavedSearch {
    pub name: String,
    pub conditions: Vec<SearchCondition>,
    pub options: SearchOptions,
    /// Conditions that could not be converted, with the reason.
    pub skipped: Vec<String>,
}

fn map_zotero_operator(op: &str) -> Option<Operator> {
    match op {
        "is" => Some(Operator::Is),
        "isNot" => Some(Operator::IsNot),
        "contains" => Some(Operator::Contains),
        "doesNotContain" => Some(Operator::DoesNotContain),
        "beginsWith" => Some(Operator::BeginsWith),
        "isLessThan" | "isBefore" => Some(Operator::IsBefore),
        "isGreaterThan" | "isAfter" => Some(Operator::IsAfter),
        "isInTheLast" => Some(Operator::IsInTheLast),
        _ => None,
    }
}

fn is_zotero_ignored(c: &str) -> bool {
    matches!(
        c,
        "libraryID"
            | "tempTable"
            | "noChildren"
            | "includeParentsAndChildren"
            | "includeParents"
            | "includeChildren"
            | "recursive"
            | "deleted"
            | "joinMode"
    )
}

fn truthy(v: &str) -> bool {
    let t = js_trim(v);
    t.eq_ignore_ascii_case("true") || t == "1"
}

/// Pure conversion of one Zotero search's raw condition rows.
pub fn convert_conditions(name: &str, rows: &[ZoteroRawCondition]) -> ZoteroSavedSearch {
    let mut options = DEFAULT_OPTIONS;
    let mut conditions = Vec::new();
    let mut skipped = Vec::new();

    for r in rows {
        let c = r.condition.as_str();
        match c {
            "joinMode" => {
                options.match_mode = if r.operator == "any" {
                    MatchMode::Any
                } else {
                    MatchMode::All
                };
            }
            "noChildren" => {
                options.top_level_only = truthy(&r.operator) || truthy(&r.value);
            }
            "includeParentsAndChildren" | "includeParents" | "includeChildren" => {
                options.include_parents_and_children = truthy(&r.operator) || truthy(&r.value);
            }
            "recursive" => {
                options.search_subcollections = truthy(&r.operator) || truthy(&r.value);
            }
            "deleted" => {
                options.include_trash = truthy(&r.operator) || truthy(&r.value);
            }
            _ => {}
        }
        if is_zotero_ignored(c) {
            continue;
        }
        let Some(op) = map_zotero_operator(&r.operator) else {
            skipped.push(format!(
                "{c} {} {}: unsupported operator",
                r.operator, r.value
            ));
            continue;
        };
        if c == "quicksearch-titleAndCreator" {
            conditions.push(SearchCondition {
                field: "title".to_owned(),
                operator: Operator::Contains,
                value: r.value.clone(),
            });
            conditions.push(SearchCondition {
                field: "creator".to_owned(),
                operator: Operator::Contains,
                value: r.value.clone(),
            });
            options.match_mode = MatchMode::Any;
            continue;
        }
        let field = if matches!(
            c,
            "anyField" | "quicksearch-fields" | "quicksearch-everything"
        ) {
            "anyField"
        } else {
            c
        };
        let single = serde_json::json!([{
            "field": field,
            "operator": op.as_str(),
            "value": r.value,
        }]);
        match normalize_conditions(&single) {
            Ok(mut norm) => conditions.append(&mut norm),
            Err(e) => skipped.push(format!("{c} {} {}: {e}", r.operator, r.value)),
        }
    }

    let opts_val = serde_json::to_value(options).unwrap_or(Value::Null);
    let norm_opts = normalize_options(&opts_val).unwrap_or(options);
    ZoteroSavedSearch {
        name: name.to_owned(),
        conditions,
        options: norm_opts,
        skipped,
    }
}

/// Reads every saved search from a Zotero database handle.
pub fn read_zotero_saved_searches(zdb: &dyn SqlBackend) -> CoreResult<Vec<ZoteroSavedSearch>> {
    let searches = zdb.query_rows(
        "SELECT savedSearchID AS id, savedSearchName AS name FROM savedSearches ORDER BY savedSearchName COLLATE NOCASE",
        &[],
    )?;
    let mut out = Vec::with_capacity(searches.len());
    for s in searches {
        let Some(id) = s.get_i64("id") else {
            continue;
        };
        let name = s.get_str("name").unwrap_or("");
        let cond_rows = zdb.query_rows(
            "SELECT condition, operator, value FROM savedSearchConditions WHERE savedSearchID = ? ORDER BY searchConditionID",
            &[SqlValue::Integer(id)],
        )?;
        let raw: Vec<ZoteroRawCondition> = cond_rows
            .into_iter()
            .map(|r| ZoteroRawCondition {
                condition: r.get_str("condition").unwrap_or("").to_owned(),
                operator: r.get_str("operator").unwrap_or("").to_owned(),
                value: r.get_str("value").unwrap_or("").to_owned(),
            })
            .collect();
        out.push(convert_conditions(name, &raw));
    }
    Ok(out)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::search::fts::rebuild_search_index;
    use serde_json::json;
    use zn_base::util::venue::venue_of_value;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    const NOW_MS: i64 = 1_775_000_000_000; // 2026-03-31T23:33:20Z

    fn creator_name(c: &Value) -> &str {
        for k in ["lastName", "name", "firstName"] {
            if let Some(s) = c.get(k).and_then(Value::as_str) {
                let t = s.trim();
                if !t.is_empty() {
                    return t;
                }
            }
        }
        ""
    }

    fn creators_summary(data: &Value) -> String {
        let Some(arr) = data.get("creators").and_then(Value::as_array) else {
            return String::new();
        };
        if arr.is_empty() {
            return String::new();
        }
        let authors: Vec<&Value> = arr
            .iter()
            .filter(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"))
            .collect();
        let list: Vec<&Value> = if authors.is_empty() {
            arr.iter().collect()
        } else {
            authors
        };
        let names: Vec<&str> = list
            .into_iter()
            .map(creator_name)
            .filter(|s| !s.is_empty())
            .collect();
        match names.len() {
            0 => String::new(),
            1 => names[0].to_owned(),
            2 => format!("{} and {}", names[0], names[1]),
            _ => format!("{} et al.", names[0]),
        }
    }

    fn parse_year(date: Option<&str>) -> Option<i64> {
        let s = date?;
        let bytes = s.as_bytes();
        for i in 0..bytes.len() {
            if i + 4 <= bytes.len() && bytes[i..i + 4].iter().all(u8::is_ascii_digit) {
                let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
                let next_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
                if prev_ok && next_ok {
                    return s[i..i + 4].parse().ok();
                }
            }
        }
        None
    }

    fn strip_html_basic(html: &str) -> String {
        zn_base::html::strip_html(html)
    }

    fn insert_item(db: &dyn SqlBackend, mut data: Value, parent: Option<&str>, deleted: i64) {
        let key = data["key"].as_str().unwrap().to_owned();
        let item_type = data["itemType"].as_str().unwrap().to_owned();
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
        let cs = creators_summary(&data);
        let year = parse_year(data.get("date").and_then(Value::as_str));
        let publication = venue_of_value(&data, Some(&item_type));
        let now = data
            .get("dateAdded")
            .and_then(Value::as_str)
            .unwrap_or("2024-01-01T00:00:00Z")
            .to_owned();
        let dm = data
            .get("dateModified")
            .and_then(Value::as_str)
            .unwrap_or(&now)
            .to_owned();
        data.as_object_mut()
            .unwrap()
            .insert("dateAdded".to_owned(), json!(now));
        data.as_object_mut()
            .unwrap()
            .insert("dateModified".to_owned(), json!(dm));

        db.execute(
            "INSERT INTO items(key, item_type, parent_key, title, creators_summary, year, publication, data, date_added, date_modified, deleted) \
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                SqlValue::Text(key.clone()),
                SqlValue::Text(item_type),
                parent.map(|s| SqlValue::Text(s.to_owned())).unwrap_or(SqlValue::Null),
                SqlValue::Text(title),
                SqlValue::Text(cs),
                year.map(SqlValue::Integer).unwrap_or(SqlValue::Null),
                publication.map(SqlValue::Text).unwrap_or(SqlValue::Null),
                SqlValue::Text(data.to_string()),
                SqlValue::Text(now),
                SqlValue::Text(dm),
                SqlValue::Integer(deleted),
            ],
        )
        .unwrap();

        if let Some(tags) = data.get("tags").and_then(Value::as_array) {
            for t in tags {
                if let Some(tag) = t.get("tag").and_then(Value::as_str) {
                    db.execute(
                        "INSERT INTO item_tags(item_key, tag, type) VALUES(?, ?, 0)",
                        &[SqlValue::Text(key.clone()), SqlValue::Text(tag.to_owned())],
                    )
                    .unwrap();
                }
            }
        }
    }

    fn insert_attachment(db: &dyn SqlBackend, key: &str, parent: &str, content_type: &str) {
        insert_item(
            db,
            json!({
                "key": key,
                "itemType": "attachment",
                "title": format!("att {key}"),
                "contentType": content_type,
                "linkMode": "imported_file",
                "parentItem": parent,
            }),
            Some(parent),
            0,
        );
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES(?, 'imported_file', ?, NULL)",
            &[SqlValue::Text(key.to_owned()), SqlValue::Text(content_type.to_owned())],
        )
        .unwrap();
    }

    fn build_search_fixture() -> RusqliteBackend {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let days_ago_2 = format_iso_utc_secs(NOW_MS - 2 * 86_400_000);

        insert_item(
            &db,
            json!({
                "key": "AAAAAAA1",
                "itemType": "journalArticle",
                "title": "Deep learning for radiology",
                "creators": [
                    { "creatorType": "author", "firstName": "Ann", "lastName": "Smith" },
                    { "creatorType": "author", "firstName": "Bob", "lastName": "Jones" },
                ],
                "date": "2020-05-01",
                "abstractNote": "We study neural networks applied to chest imaging.",
                "publicationTitle": "Journal of Medical AI",
                "tags": [{ "tag": "ml" }, { "tag": "imaging" }],
                "collections": ["COLLAAA1"],
                "dateAdded": "2024-03-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "NOTE0001",
                "itemType": "note",
                "note": "<p>Great <b>transformer</b> paper</p>",
                "parentItem": "AAAAAAA1",
            }),
            Some("AAAAAAA1"),
            0,
        );
        insert_attachment(&db, "ATT00001", "AAAAAAA1", "text/html");
        insert_attachment(&db, "ATT00002", "AAAAAAA1", "application/pdf");
        db.execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at) VALUES('ATT00002', ?, 'zotero-cache', '2024-01-01T00:00:00Z')",
            &[SqlValue::Text("convolutional segmentation of pulmonary nodules in lung scans".to_owned())],
        )
        .unwrap();
        insert_item(
            &db,
            json!({
                "key": "BBBBBBB2",
                "itemType": "book",
                "title": "Surgical anatomy",
                "creators": [{ "creatorType": "author", "firstName": "Cara", "lastName": "Brown" }],
                "date": "2018",
                "tags": [{ "tag": "imaging" }],
                "dateAdded": "2024-02-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "CCCCCCC3",
                "itemType": "journalArticle",
                "title": "Trashed article about zebras",
                "dateAdded": "2024-01-15T00:00:00Z",
            }),
            None,
            1,
        );
        insert_item(
            &db,
            json!({
                "key": "DDDDDDD4",
                "itemType": "journalArticle",
                "title": "Zebra genetics",
                "creators": [
                    { "creatorType": "author", "lastName": "Lee" },
                    { "creatorType": "author", "lastName": "Kim" },
                ],
                "date": "March 2022",
                "dateAdded": "2024-04-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "EEEEEEE5",
                "itemType": "conferencePaper",
                "title": "Paper on kidneys",
                "proceedingsTitle": "Kidney Congress",
                "DOI": "10.1/xyz",
                "date": "2021-11-15",
                "dateAdded": days_ago_2,
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "FFFFFFF6",
                "itemType": "note",
                "note": "<p>standalone zebra note</p>",
                "dateAdded": "2023-06-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "GGGGGGG7",
                "itemType": "journalArticle",
                "title": "Obscure findings",
                "date": "2019",
                "dateAdded": "2023-01-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "NOTE0002",
                "itemType": "note",
                "note": "<p>rare keyword quokka</p>",
                "parentItem": "GGGGGGG7",
            }),
            Some("GGGGGGG7"),
            0,
        );
        db.execute(
            "INSERT INTO collections(key, name) VALUES('COLLAAA1', 'Radiology')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collections(key, name, parent_key) VALUES('COLLAAA2', 'Sub', 'COLLAAA1')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collection_items VALUES('COLLAAA1', 'AAAAAAA1')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collection_items VALUES('COLLAAA2', 'BBBBBBB2')",
            &[],
        )
        .unwrap();
        rebuild_search_index(&db).unwrap();
        db
    }

    fn cond(field: &str, operator: Operator, value: &str) -> SearchCondition {
        SearchCondition {
            field: field.to_owned(),
            operator,
            value: value.to_owned(),
        }
    }

    fn k(nums: &[u8]) -> Vec<String> {
        let mut out: Vec<String> = nums
            .iter()
            .map(|&x| {
                let ch = (b'A' + x - 1) as char;
                format!("{}{x}", ch.to_string().repeat(7))
            })
            .collect();
        out.sort();
        out
    }

    fn run_eval(
        db: &dyn SqlBackend,
        conditions: Vec<SearchCondition>,
        options: SearchOptions,
    ) -> Vec<String> {
        let def = SearchDefinition {
            conditions,
            options,
        };
        let compiled = compile_search(db, &def, NOW_MS).unwrap();
        let trash_sql = if compiled.include_trash {
            "1"
        } else {
            "i.deleted = 0"
        };
        let sql = format!(
            "SELECT i.key FROM items i WHERE i.parent_key IS NULL AND i.item_type <> 'annotation' AND {trash_sql} AND i.library_id = 1 AND ({}) ORDER BY i.key",
            compiled.sql
        );
        db.query_rows(&sql, &compiled.params)
            .unwrap()
            .into_iter()
            .map(|r| r.get_str("key").unwrap().to_owned())
            .collect()
    }

    #[test]
    fn title_and_creator_operators() {
        let db = build_search_fixture();
        assert_eq!(
            run_eval(
                &db,
                vec![cond("title", Operator::Contains, "radiology")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("title", Operator::Is, "SURGICAL ANATOMY")],
                DEFAULT_OPTIONS
            ),
            k(&[2])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("title", Operator::BeginsWith, "zebra")],
                DEFAULT_OPTIONS
            ),
            k(&[4])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("title", Operator::DoesNotContain, "zebra")],
                DEFAULT_OPTIONS
            ),
            k(&[1, 2, 5, 7])
        );
        assert!(run_eval(
            &db,
            vec![cond("title", Operator::IsNot, "Zebra genetics")],
            DEFAULT_OPTIONS
        )
        .contains(&"AAAAAAA1".to_owned()));
        assert!(run_eval(
            &db,
            vec![cond("title", Operator::Contains, "100%")],
            DEFAULT_OPTIONS
        )
        .is_empty());

        assert_eq!(
            run_eval(
                &db,
                vec![cond("creator", Operator::Contains, "smith")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("creator", Operator::Is, "Jones")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("creator", Operator::Is, "Ann Smith")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("creator", Operator::Is, "Smith, Ann")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("creator", Operator::BeginsWith, "Kim")],
                DEFAULT_OPTIONS
            ),
            k(&[4])
        );
        assert!(!run_eval(
            &db,
            vec![cond("creator", Operator::DoesNotContain, "Smith")],
            DEFAULT_OPTIONS
        )
        .contains(&"AAAAAAA1".to_owned()));
    }

    #[test]
    fn a_last_name_and_an_initial_are_of_the_same_creator() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, names) in [
            ("INITIAL1", vec![("Ann", "Lee"), ("J.", "Smith")]),
            ("INITIALS", vec![("J. K.", "Smith")]),
            ("FULLNAME", vec![("John", "Smith")]),
            ("ALLUPPER", vec![("JOHN", "SMITH")]),
            ("OTHERONE", vec![("Jane", "Miller"), ("Peter", "Smith")]),
            ("SMITHERS", vec![("John", "Smithers")]),
            ("BLACKSMI", vec![("John", "Blacksmith")]),
            ("PARTICLE", vec![("Jan", "van der Berg")]),
        ] {
            let creators: Vec<Value> =
                names.iter().map(|(first, last)| json!({ "creatorType": "author", "firstName": first, "lastName": last })).collect();
            insert_item(&db, json!({ "key": key, "itemType": "journalArticle", "title": "A paper", "creators": creators }), None, 0);
        }
        let find = |op, name: &str| {
            let mut found = run_eval(&db, vec![cond("creator", op, name)], DEFAULT_OPTIONS);
            found.sort();
            found
        };
        let smith = ["ALLUPPER", "FULLNAME", "INITIAL1", "INITIALS"];
        assert_eq!(find(Operator::BeginsWith, "Smith, J"), smith);
        assert_eq!(find(Operator::BeginsWith, "smith, john"), ["ALLUPPER", "FULLNAME"]);
        assert_eq!(find(Operator::BeginsWith, "Smith, J. K"), ["INITIALS"]);
        assert_eq!(find(Operator::BeginsWith, "van der Berg, J"), ["PARTICLE"]);
        assert_eq!(find(Operator::Contains, "Smith, J"), ["ALLUPPER", "BLACKSMI", "FULLNAME", "INITIAL1", "INITIALS"]);
        assert_eq!(find(Operator::DoesNotContain, "Smith, J"), ["OTHERONE", "PARTICLE", "SMITHERS"]);
    }

    #[test]
    fn year_date_and_datetime_operators() {
        let db = build_search_fixture();
        assert_eq!(
            run_eval(
                &db,
                vec![cond("year", Operator::Is, "2018")],
                DEFAULT_OPTIONS
            ),
            k(&[2])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("year", Operator::IsBefore, "2020")],
                DEFAULT_OPTIONS
            ),
            k(&[2, 7])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("year", Operator::IsAfter, "2020")],
                DEFAULT_OPTIONS
            ),
            k(&[4, 5])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("date", Operator::Is, "2020-05-01")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("date", Operator::Is, "2020")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("date", Operator::IsBefore, "2020-01-01")],
                DEFAULT_OPTIONS
            ),
            k(&[2, 7])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("date", Operator::IsAfter, "2021-06")],
                DEFAULT_OPTIONS
            ),
            k(&[4, 5])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("date", Operator::IsAfter, "May 2020")],
                DEFAULT_OPTIONS
            ),
            k(&[4, 5])
        );
        assert!(compile_search(
            &db,
            &SearchDefinition {
                conditions: vec![cond("date", Operator::Is, "someday")],
                options: DEFAULT_OPTIONS
            },
            NOW_MS
        )
        .is_err());
        assert!(compile_search(
            &db,
            &SearchDefinition {
                conditions: vec![cond("year", Operator::Is, "abc")],
                options: DEFAULT_OPTIONS
            },
            NOW_MS
        )
        .is_err());

        assert_eq!(
            run_eval(
                &db,
                vec![cond("dateAdded", Operator::IsAfter, "2024-02-15")],
                DEFAULT_OPTIONS
            ),
            k(&[1, 4, 5])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("dateAdded", Operator::IsBefore, "2024-02-15")],
                DEFAULT_OPTIONS
            ),
            k(&[2, 6, 7])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("dateAdded", Operator::Is, "2024-03-01")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("dateAdded", Operator::Is, "2024-03")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("dateAdded", Operator::IsInTheLast, "7 days")],
                DEFAULT_OPTIONS
            ),
            k(&[5])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("dateModified", Operator::IsInTheLast, "1 year")],
                DEFAULT_OPTIONS
            ),
            k(&[5])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("dateAdded", Operator::IsInTheLast, "10 years")],
                DEFAULT_OPTIONS
            )
            .len(),
            6
        );
        assert!(compile_search(
            &db,
            &SearchDefinition {
                conditions: vec![cond("dateAdded", Operator::IsInTheLast, "soon")],
                options: DEFAULT_OPTIONS
            },
            NOW_MS
        )
        .is_err());

        assert_eq!(parse_date_value("1 May 2020").unwrap(), "2020-05-01");
        assert_eq!(parse_date_value("2020/5/3").unwrap(), "2020-05-03");
        assert_eq!(parse_date_value("May 2020").unwrap(), "2020-05");
        assert_eq!(
            parse_in_the_last("1 week", 1_704_672_000_000).unwrap(),
            "2024-01-01T00:00:00Z"
        ); // 2024-01-08T00:00:00Z
        assert_eq!(
            parse_in_the_last("2 months", 1_710_460_800_000).unwrap(),
            "2024-01-15T00:00:00Z"
        ); // 2024-03-15T00:00:00Z
    }

    #[test]
    fn schema_fields_tags_match_collections_notes_attachments_fulltext_anyfield_trash_and_lifting()
    {
        let db = build_search_fixture();

        // schema fields & base-field mapping
        assert_eq!(
            run_eval(
                &db,
                vec![cond("publicationTitle", Operator::Contains, "kidney")],
                DEFAULT_OPTIONS
            ),
            k(&[5])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("publicationTitle", Operator::BeginsWith, "Journal of")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("DOI", Operator::Is, "10.1/xyz")],
                DEFAULT_OPTIONS
            ),
            k(&[5])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("doi", Operator::Contains, "xyz")],
                DEFAULT_OPTIONS
            ),
            k(&[5])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("abstractNote", Operator::Contains, "chest")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("itemType", Operator::Is, "book")],
                DEFAULT_OPTIONS
            ),
            k(&[2])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("itemType", Operator::IsNot, "journalArticle")],
                DEFAULT_OPTIONS
            ),
            k(&[2, 5, 6])
        );

        // tags
        assert_eq!(
            run_eval(&db, vec![cond("tag", Operator::Is, "ML")], DEFAULT_OPTIONS),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("tag", Operator::Is, "imaging")],
                DEFAULT_OPTIONS
            ),
            k(&[1, 2])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("tag", Operator::IsNot, "imaging")],
                DEFAULT_OPTIONS
            ),
            k(&[4, 5, 6, 7])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("tag", Operator::Contains, "mag")],
                DEFAULT_OPTIONS
            ),
            k(&[1, 2])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("tag", Operator::BeginsWith, "m")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("tag", Operator::DoesNotContain, "mag")],
                DEFAULT_OPTIONS
            ),
            k(&[4, 5, 6, 7])
        );

        // match all vs any
        let cs = vec![
            cond("tag", Operator::Is, "imaging"),
            cond("year", Operator::Is, "2018"),
        ];
        assert_eq!(run_eval(&db, cs.clone(), DEFAULT_OPTIONS), k(&[2]));
        let any_opts = SearchOptions {
            match_mode: MatchMode::Any,
            ..DEFAULT_OPTIONS
        };
        assert_eq!(run_eval(&db, cs, any_opts), k(&[1, 2]));
        assert_eq!(
            run_eval(
                &db,
                vec![
                    cond("tag", Operator::Is, "imaging"),
                    cond("creator", Operator::Contains, "kim")
                ],
                any_opts
            ),
            k(&[1, 2, 4])
        );

        // collections & subcollections
        assert_eq!(
            run_eval(
                &db,
                vec![cond("collection", Operator::Is, "COLLAAA1")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        let sub_opts = SearchOptions {
            search_subcollections: true,
            ..DEFAULT_OPTIONS
        };
        assert_eq!(
            run_eval(
                &db,
                vec![cond("collection", Operator::Is, "COLLAAA1")],
                sub_opts
            ),
            k(&[1, 2])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("collection", Operator::Is, "Radiology")],
                sub_opts
            ),
            k(&[1, 2])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("collection", Operator::Is, "0_COLLAAA2")],
                DEFAULT_OPTIONS
            ),
            k(&[2])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("collection", Operator::IsNot, "COLLAAA1")],
                sub_opts
            ),
            k(&[4, 5, 6, 7])
        );
        assert!(run_eval(
            &db,
            vec![cond("collection", Operator::Is, "NOPE")],
            DEFAULT_OPTIONS
        )
        .is_empty());

        // notes, attachments, fulltext
        assert_eq!(
            run_eval(
                &db,
                vec![cond("note", Operator::Contains, "transformer")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        let top_opts = SearchOptions {
            top_level_only: true,
            ..DEFAULT_OPTIONS
        };
        assert!(run_eval(
            &db,
            vec![cond("note", Operator::Contains, "transformer")],
            top_opts
        )
        .is_empty());
        assert_eq!(
            run_eval(
                &db,
                vec![cond("note", Operator::Contains, "quokka")],
                DEFAULT_OPTIONS
            ),
            k(&[7])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("note", Operator::Contains, "standalone")],
                DEFAULT_OPTIONS
            ),
            k(&[6])
        );
        assert!(!run_eval(
            &db,
            vec![cond("note", Operator::DoesNotContain, "transformer")],
            DEFAULT_OPTIONS
        )
        .contains(&"AAAAAAA1".to_owned()));
        assert_eq!(
            run_eval(
                &db,
                vec![cond("attachmentFileType", Operator::Is, "pdf")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("attachmentFileType", Operator::Is, "snapshot")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert!(run_eval(
            &db,
            vec![cond("attachmentFileType", Operator::Is, "audio")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        assert!(!run_eval(
            &db,
            vec![cond("attachmentFileType", Operator::IsNot, "pdf")],
            DEFAULT_OPTIONS
        )
        .contains(&"AAAAAAA1".to_owned()));
        assert_eq!(
            run_eval(
                &db,
                vec![cond("attachmentFileType", Operator::Is, "application/pdf")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert!(compile_search(
            &db,
            &SearchDefinition {
                conditions: vec![cond("attachmentFileType", Operator::Is, "bogus")],
                options: DEFAULT_OPTIONS
            },
            NOW_MS
        )
        .is_err());
        assert_eq!(
            run_eval(
                &db,
                vec![cond(
                    "fulltextContent",
                    Operator::Contains,
                    "pulmonary nodules"
                )],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("fulltextContent", Operator::Contains, "pulmon*")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert!(run_eval(
            &db,
            vec![cond("fulltextContent", Operator::Contains, "quokka")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        assert!(!run_eval(
            &db,
            vec![cond(
                "fulltextContent",
                Operator::DoesNotContain,
                "pulmonary"
            )],
            DEFAULT_OPTIONS
        )
        .contains(&"AAAAAAA1".to_owned()));

        // anyField
        assert_eq!(
            run_eval(
                &db,
                vec![cond("anyField", Operator::Contains, "chest imaging")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert!(run_eval(
            &db,
            vec![cond("anyField", Operator::Contains, "ml")],
            DEFAULT_OPTIONS
        )
        .contains(&"AAAAAAA1".to_owned()));
        assert_eq!(
            run_eval(
                &db,
                vec![cond("anyField", Operator::Contains, "jones")],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("anyField", Operator::Is, "10.1/xyz")],
                DEFAULT_OPTIONS
            ),
            k(&[5])
        );
        assert!(run_eval(
            &db,
            vec![cond("anyField", Operator::Contains, "journalArticle")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        assert!(!run_eval(
            &db,
            vec![cond("anyField", Operator::DoesNotContain, "chest")],
            DEFAULT_OPTIONS
        )
        .contains(&"AAAAAAA1".to_owned()));

        // trash
        assert!(run_eval(
            &db,
            vec![cond("title", Operator::Contains, "zebras")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        let trash_opts = SearchOptions {
            include_trash: true,
            ..DEFAULT_OPTIONS
        };
        assert_eq!(
            run_eval(
                &db,
                vec![cond("title", Operator::Contains, "zebras")],
                trash_opts
            ),
            k(&[3])
        );
        assert_eq!(
            run_eval(
                &db,
                vec![cond("title", Operator::Contains, "zebra")],
                trash_opts
            ),
            k(&[3, 4, 6])
        );

        // includeParentsAndChildren
        assert!(run_eval(
            &db,
            vec![cond("title", Operator::Contains, "att ATT00002")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        let lift_opts = SearchOptions {
            include_parents_and_children: true,
            ..DEFAULT_OPTIONS
        };
        assert_eq!(
            run_eval(
                &db,
                vec![cond("title", Operator::Contains, "att ATT00002")],
                lift_opts
            ),
            k(&[1])
        );
        let lift_top = SearchOptions {
            include_parents_and_children: true,
            top_level_only: true,
            ..DEFAULT_OPTIONS
        };
        assert!(run_eval(
            &db,
            vec![cond("title", Operator::Contains, "att ATT00002")],
            lift_top
        )
        .is_empty());
        let split = vec![
            cond("title", Operator::Contains, "att ATT00002"),
            cond("tag", Operator::Is, "ml"),
        ];
        assert_eq!(run_eval(&db, split.clone(), lift_opts), k(&[1]));
        assert!(run_eval(&db, split, DEFAULT_OPTIONS).is_empty());

        // blank conditions & empty
        assert_eq!(
            run_eval(
                &db,
                vec![
                    cond("title", Operator::Contains, "radiology"),
                    cond("tag", Operator::Is, "   ")
                ],
                DEFAULT_OPTIONS
            ),
            k(&[1])
        );
        assert!(run_eval(
            &db,
            vec![cond("title", Operator::Contains, "")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        assert!(
            compile_search(&db, &SearchDefinition::default(), NOW_MS)
                .unwrap()
                .empty
        );

        // hostile input
        let evil = "'); DROP TABLE items; --";
        assert!(run_eval(
            &db,
            vec![cond("title", Operator::Contains, evil)],
            DEFAULT_OPTIONS
        )
        .is_empty());
        assert!(run_eval(&db, vec![cond("tag", Operator::Is, evil)], DEFAULT_OPTIONS).is_empty());
        assert!(run_eval(
            &db,
            vec![cond("anyField", Operator::Contains, evil)],
            DEFAULT_OPTIONS
        )
        .is_empty());
        assert!(run_eval(
            &db,
            vec![cond("fulltextContent", Operator::Contains, "\" OR \"\"=\"")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        assert!(compile_search(
            &db,
            &SearchDefinition {
                conditions: vec![cond("title') OR 1=1 --", Operator::Is, "x")],
                options: DEFAULT_OPTIONS
            },
            NOW_MS
        )
        .is_err());
        assert!(compile_search(
            &db,
            &SearchDefinition {
                conditions: vec![cond("tag", Operator::IsBefore, "x")],
                options: DEFAULT_OPTIONS
            },
            NOW_MS
        )
        .is_err());
        assert!(compile_search(
            &db,
            &SearchDefinition {
                conditions: vec![cond("creator", Operator::IsBefore, "x")],
                options: DEFAULT_OPTIONS
            },
            NOW_MS
        )
        .is_err());
    }

    #[test]
    fn converts_and_reads_zotero_saved_searches() {
        let rows = [
            ("joinMode", "any", ""),
            ("tag", "is", "imaging"),
            ("title", "contains", "kidney"),
            ("year", "isGreaterThan", "2019"),
            ("dateAdded", "isInTheLast", "3 months"),
            ("collection", "is", "0_ABCD2345"),
            ("noChildren", "true", ""),
            ("recursive", "true", ""),
            ("savedSearch", "is", "XXXXXXXX"),
            ("tag", "weirdOp", "x"),
        ]
        .into_iter()
        .map(|(c, o, v)| ZoteroRawCondition {
            condition: c.to_owned(),
            operator: o.to_owned(),
            value: v.to_owned(),
        })
        .collect::<Vec<_>>();

        let s = convert_conditions("Recent imaging", &rows);
        assert_eq!(
            s.options,
            SearchOptions {
                match_mode: MatchMode::Any,
                include_parents_and_children: false,
                search_subcollections: true,
                top_level_only: true,
                include_trash: false,
            }
        );
        let formatted: Vec<String> = s
            .conditions
            .iter()
            .map(|c| format!("{} {} {}", c.field, c.operator.as_str(), c.value))
            .collect();
        assert_eq!(
            formatted,
            vec![
                "tag is imaging",
                "title contains kidney",
                "year isAfter 2019",
                "dateAdded isInTheLast 3 months",
                "collection is 0_ABCD2345",
            ]
        );
        assert_eq!(s.skipped.len(), 2);

        let z = RusqliteBackend::open_in_memory().unwrap();
        z.execute_batch(
            "CREATE TABLE savedSearches (savedSearchID INTEGER PRIMARY KEY, savedSearchName TEXT); \
             CREATE TABLE savedSearchConditions (savedSearchID INT, searchConditionID INT, condition TEXT, operator TEXT, value TEXT); \
             INSERT INTO savedSearches VALUES (1, 'Zebras'), (2, 'Empty'); \
             INSERT INTO savedSearchConditions VALUES (1, 1, 'title', 'contains', 'zebra'), (1, 2, 'creator', 'is', 'Lee'), (2, 1, 'libraryID', 'is', '1');",
        )
        .unwrap();
        let found = read_zotero_saved_searches(&z).unwrap();
        let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["Empty", "Zebras"]);
        assert_eq!(found[1].conditions.len(), 2);
    }

    include!("eval_parity_tests.rs");

    fn ids(keys: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = keys.iter().map(|s| (*s).to_owned()).collect();
        v.sort();
        v
    }

    fn item_count(db: &dyn SqlBackend) -> Option<i64> {
        db.query_rows("SELECT count(*) AS n FROM items", &[])
            .unwrap()[0]
            .get_i64("n")
    }

    /// `core/test/searches/search.test.ts` "hostile input": the parts the fixture test above does not reach.
    #[test]
    fn hostile_input_changes_nothing_and_bad_operators_or_fields_are_rejected() {
        let db = build_search_fixture();
        assert_eq!(item_count(&db), Some(11));

        let evil = "'); DROP TABLE items; --";
        for c in [
            cond("title", Operator::Contains, evil),
            cond("tag", Operator::Is, evil),
            cond("anyField", Operator::Contains, evil),
            cond("fulltextContent", Operator::Contains, "\" OR \"\"=\""),
        ] {
            assert!(
                run_eval(&db, vec![c.clone()], DEFAULT_OPTIONS).is_empty(),
                "{c:?}"
            );
        }
        assert_eq!(
            item_count(&db),
            Some(11),
            "no statement ran from a condition value"
        );

        // `year contains` is a text match on the year column, so a non-number matches nothing
        // (it does not throw); the second condition of the pair is what makes it fail.
        assert!(run_eval(
            &db,
            vec![cond("year", Operator::Contains, "x")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        let pair = SearchDefinition {
            conditions: vec![
                cond("year", Operator::Contains, "x"),
                cond("tag", Operator::IsBefore, "x"),
            ],
            options: DEFAULT_OPTIONS,
        };
        assert!(compile_search(&db, &pair, NOW_MS).is_err());

        // An operator or a field that is not on the lists is refused before any SQL is built.
        let bad_operator = normalize_conditions(
            &json!([{ "field": "title", "operator": "is; DROP", "value": "x" }]),
        )
        .unwrap_err();
        assert!(
            matches!(bad_operator, CoreError::Http { status: 400, .. }),
            "{bad_operator}"
        );
        let bad_field = normalize_conditions(
            &json!([{ "field": "title') OR 1=1 --", "operator": "is", "value": "x" }]),
        )
        .unwrap_err();
        assert!(
            matches!(bad_field, CoreError::Http { status: 400, .. }),
            "{bad_field}"
        );
        assert_eq!(item_count(&db), Some(11));
    }

    /// `core/test/zotero-compat/search.test.ts`: collections (empty, unknown key with subcollections),
    /// date-type item fields with date and text operators, base-mapped `publisher`, and non-ASCII terms.
    #[test]
    fn zotero_compat_search_collections_date_fields_base_fields_and_non_ascii() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let add = |key: &str, mut data: Value| {
            data["key"] = json!(key);
            if data.get("itemType").is_none() {
                data["itemType"] = json!("journalArticle");
            }
            insert_item(&db, data, None, 0);
        };
        add(
            "ZCREVIEW",
            json!({ "title": "T1", "publicationTitle": "Review of Finance" }),
        );
        add(
            "ZCREVUE1",
            json!({ "title": "T2", "publicationTitle": "Revue de Séance" }),
        );
        add(
            "ZCTAGGED",
            json!({ "title": "T4", "tags": [{ "tag": "résumézdia" }] }),
        );
        add("ZCGREEK1", json!({ "title": "zdiaΘΕΜΑ" }));
        add("ZCKANA01", json!({ "title": "zdiaがん" }));
        add(
            "ZCPAT001",
            json!({ "itemType": "patent", "title": "P1", "filingDate": "2019-06-08" }),
        );
        add(
            "ZCPAT002",
            json!({ "itemType": "patent", "title": "P2", "filingDate": "2021-01-15" }),
        );
        add(
            "ZCPAT003",
            json!({ "itemType": "patent", "title": "P3", "filingDate": "Foo" }),
        );
        add("ZCBYTITL", json!({ "title": "a ztcyabc b" }));
        add(
            "ZCBYCREA",
            json!({
                "title": "T5",
                "creators": [{ "creatorType": "author", "lastName": "ztcyabc", "firstName": "X" }]
            }),
        );
        add(
            "ZCBYOTHR",
            json!({ "title": "T6", "abstractNote": "a ztcyabc b" }),
        );
        add("ZCINCOLL", json!({ "title": "In collection" }));
        add("ZCINSUB1", json!({ "title": "In subcollection" }));
        add("ZCLOOSE1", json!({ "title": "Not in a collection" }));
        add(
            "ZCAUDIO1",
            json!({ "itemType": "audioRecording", "title": "A1", "label": "Some Label" }),
        );
        add(
            "ZCBOOK01",
            json!({ "itemType": "book", "title": "B1", "publisher": "Some Label" }),
        );
        db.execute(
            "INSERT INTO collections(key, name) VALUES('COLLAAA1', 'Parent')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collections(key, name, parent_key) VALUES('COLLAAA2', 'Child', 'COLLAAA1')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collections(key, name) VALUES('COLLAAA3', 'Empty')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collection_items VALUES('COLLAAA1', 'ZCINCOLL')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO collection_items VALUES('COLLAAA2', 'ZCINSUB1')",
            &[],
        )
        .unwrap();
        insert_attachment(&db, "ATTZC001", "ZCINCOLL", "text/html");
        rebuild_search_index(&db).unwrap();

        let run = |conds: Vec<SearchCondition>, opts: SearchOptions| run_eval(&db, conds, opts);
        let recursive = SearchOptions {
            search_subcollections: true,
            ..DEFAULT_OPTIONS
        };

        // collections
        assert_eq!(
            run(
                vec![cond("collection", Operator::Is, "COLLAAA1")],
                DEFAULT_OPTIONS
            ),
            ids(&["ZCINCOLL"])
        );
        let not_in = run(
            vec![cond("collection", Operator::IsNot, "COLLAAA1")],
            DEFAULT_OPTIONS,
        );
        assert!(!not_in.contains(&"ZCINCOLL".to_owned()));
        assert!(not_in.contains(&"ZCLOOSE1".to_owned()));
        assert!(not_in.contains(&"ZCINSUB1".to_owned()));
        assert!(run(
            vec![cond("collection", Operator::Is, "COLLAAA3")],
            DEFAULT_OPTIONS
        )
        .is_empty());
        assert_eq!(
            run(
                vec![cond("collection", Operator::Is, "COLLAAA1")],
                recursive
            ),
            ids(&["ZCINCOLL", "ZCINSUB1"])
        );
        assert!(
            run(
                vec![cond("collection", Operator::Is, "NOSUCHKY")],
                recursive
            )
            .is_empty(),
            "an unknown collection matches nothing, also with subcollections"
        );

        // tag, `is` in a different case, snapshot attachment
        assert_eq!(
            run(
                vec![cond("tag", Operator::Is, "résumézdia")],
                DEFAULT_OPTIONS
            ),
            ids(&["ZCTAGGED"])
        );
        assert_eq!(
            run(
                vec![cond("publicationTitle", Operator::Is, "review of finance")],
                DEFAULT_OPTIONS
            ),
            ids(&["ZCREVIEW"])
        );
        assert_eq!(
            run(
                vec![cond("attachmentFileType", Operator::Is, "snapshot")],
                DEFAULT_OPTIONS
            ),
            ids(&["ZCINCOLL"])
        );

        // a date-type item field compares as a date and still takes text operators
        let before = run(
            vec![cond("filingDate", Operator::IsBefore, "2020")],
            DEFAULT_OPTIONS,
        );
        assert!(before.contains(&"ZCPAT001".to_owned()), "{before:?}");
        assert!(!before.contains(&"ZCPAT002".to_owned()));
        assert!(
            !before.contains(&"ZCPAT003".to_owned()),
            "an unreadable date is never before"
        );
        let contains = run(
            vec![cond("filingDate", Operator::Contains, "2021")],
            DEFAULT_OPTIONS,
        );
        assert!(contains.contains(&"ZCPAT002".to_owned()), "{contains:?}");
        assert!(!contains.contains(&"ZCPAT001".to_owned()));

        // title OR creator, and doesNotContain
        let any_opts = SearchOptions {
            match_mode: MatchMode::Any,
            ..DEFAULT_OPTIONS
        };
        assert_eq!(
            run(
                vec![
                    cond("title", Operator::Contains, "ztcyabc"),
                    cond("creator", Operator::Contains, "ztcyabc")
                ],
                any_opts
            ),
            ids(&["ZCBYCREA", "ZCBYTITL"]),
            "the abstract match (ZCBYOTHR) is not a title or creator match"
        );
        let without = run(
            vec![cond("title", Operator::DoesNotContain, "ztcyabc")],
            DEFAULT_OPTIONS,
        );
        assert!(without.contains(&"ZCLOOSE1".to_owned()));
        assert!(!without.contains(&"ZCBYTITL".to_owned()));

        // a base field searches every type that maps a field onto it (audioRecording.label -> publisher)
        assert_eq!(
            run(
                vec![cond("publisher", Operator::Is, "Some Label")],
                DEFAULT_OPTIONS
            ),
            ids(&["ZCAUDIO1", "ZCBOOK01"])
        );

        // non-ASCII terms: the stored case matches, voiced and unvoiced kana differ
        assert_eq!(
            run(
                vec![cond("title", Operator::Contains, "zdiaΘΕΜΑ")],
                DEFAULT_OPTIONS
            ),
            ids(&["ZCGREEK1"])
        );
        assert_eq!(
            run(
                vec![cond("title", Operator::Contains, "zdiaがん")],
                DEFAULT_OPTIONS
            ),
            ids(&["ZCKANA01"])
        );
        assert!(run(
            vec![cond("title", Operator::Contains, "zdiaかん")],
            DEFAULT_OPTIONS
        )
        .is_empty());
    }

    #[test]
    fn proof_compile_search_zn_funcs_vs_pure_sql_exact_result_equivalence() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let recent_iso = format_iso_utc_secs(NOW_MS - 2 * 86_400_000);
        let recent_day = &recent_iso[..10];

        // 1. Standard item with 2-char tokens, full ISO date, creators, and child items
        insert_item(
            &db,
            json!({
                "key": "EQ000001",
                "itemType": "journalArticle",
                "title": "Deep learning in AI & CT imaging",
                "creators": [
                    { "creatorType": "author", "firstName": "Bo", "lastName": "Li" },
                    { "creatorType": "author", "firstName": "Renée", "lastName": "Müller" }
                ],
                "date": "2020-05-01T10:30:00Z",
                "abstractNote": "100% accuracy on lung_scan benchmarks with path\\v1.",
                "tags": [{ "tag": "ai" }],
                "dateAdded": "2024-03-01T00:00:00Z",
            }),
            None,
            0,
        );
        // Child attachment & child note to exercise alias `ch` with includeParentsAndChildren
        insert_attachment(&db, "EQATT001", "EQ000001", "application/pdf");
        insert_item(
            &db,
            json!({
                "key": "EQNOTE01",
                "itemType": "note",
                "note": "<p>Child note with 2-char token ML and 50% gain</p>",
                "parentItem": "EQ000001",
            }),
            Some("EQ000001"),
            0,
        );

        // 2. Item with 2-char tag "ml" ONLY in `item_tags` (NOT mirrored in `items.data`!)
        insert_item(
            &db,
            json!({
                "key": "EQ000002",
                "itemType": "book",
                "title": "Classical anatomy atlas",
                "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Vance" }],
                "date": "2019",
                "dateAdded": "2023-06-01T00:00:00Z",
            }),
            None,
            0,
        );
        db.execute(
            "INSERT INTO item_tags(item_key, tag, type) VALUES('EQ000002', 'ml', 0)",
            &[],
        )
        .unwrap();

        // 3. Item with non-ISO date string (falls back to `i.year`) and Unicode title/creator
        insert_item(
            &db,
            json!({
                "key": "EQ000003",
                "itemType": "journalArticle",
                "title": "Café 東京 ΘΕΜΑ がん study",
                "creators": [{ "creatorType": "author", "firstName": "Søren", "lastName": "Kierkegaard" }],
                "date": "March 2022",
                "dateAdded": "2024-04-01T00:00:00Z",
            }),
            None,
            0,
        );

        // 4. Patent items exercising `filingDate` (year_fallback = false) across valid/partial/invalid dates
        insert_item(
            &db,
            json!({
                "key": "EQ000004",
                "itemType": "patent",
                "title": "Sensor array X",
                "filingDate": "2021-07",
                "date": recent_day,
                "dateAdded": recent_iso,
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "EQ000005",
                "itemType": "patent",
                "title": "Unparseable date patent",
                "filingDate": "Foo",
                "date": "someday",
                "dateAdded": "2022-01-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "EQ000006",
                "itemType": "patent",
                "title": "Exact four digit filing year",
                "filingDate": "2020",
                "date": "2020",
                "dateAdded": "2022-06-15T00:00:00Z",
            }),
            None,
            0,
        );

        // 5. Standalone notes with ASCII, wildcards, and Unicode
        insert_item(
            &db,
            json!({
                "key": "EQ000007",
                "itemType": "note",
                "note": "<p>Standalone ML note with 100% and a_b and path\\x and Café</p>",
                "dateAdded": "2023-01-01T00:00:00Z",
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "EQ000008",
                "itemType": "journalArticle",
                "title": "Literal wildcard 100% and a_b",
                "date": "2024-05-17",
                "dateAdded": "2024-05-17T00:00:00Z",
            }),
            None,
            0,
        );

        rebuild_search_index(&db).unwrap();

        let lift_opts = SearchOptions {
            include_parents_and_children: true,
            ..DEFAULT_OPTIONS
        };
        let top_opts = SearchOptions {
            top_level_only: true,
            ..DEFAULT_OPTIONS
        };
        let any_opts = SearchOptions {
            match_mode: MatchMode::Any,
            ..DEFAULT_OPTIONS
        };

        let exec_compiled = |compiled: &CompiledSearch| -> Vec<String> {
            let trash_sql = if compiled.include_trash {
                "1"
            } else {
                "i.deleted = 0"
            };
            let sql = format!(
                "SELECT i.key FROM items i WHERE i.parent_key IS NULL AND i.item_type <> 'annotation' AND {trash_sql} AND i.library_id = 1 AND ({}) ORDER BY i.key",
                compiled.sql
            );
            db.query_rows(&sql, &compiled.params)
                .unwrap()
                .into_iter()
                .map(|r| r.get_str("key").unwrap().to_owned())
                .collect()
        };

        let queries: Vec<(Vec<SearchCondition>, SearchOptions)> = vec![
            // 1-char & 2-char tokens (bypass quick_all -> hit zn_icontains vs LIKE)
            (vec![cond("anyField", Operator::Contains, "ml")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "ai")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "x")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::DoesNotContain, "ml")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Is, "ml")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::BeginsWith, "ct")], DEFAULT_OPTIONS),
            // Wildcards `%`, `_`, `\`
            (vec![cond("anyField", Operator::Contains, "100%")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "lung_scan")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "a_b")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "path\\v1")], DEFAULT_OPTIONS),
            // Unicode
            (vec![cond("anyField", Operator::Contains, "Café")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "東京")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "Müller")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "がん")], DEFAULT_OPTIONS),
            (vec![cond("anyField", Operator::Contains, "かん")], DEFAULT_OPTIONS),
            // Creators (2-char + Unicode)
            (vec![cond("creator", Operator::Contains, "li")], DEFAULT_OPTIONS),
            (vec![cond("creator", Operator::Is, "Bo Li")], DEFAULT_OPTIONS),
            (vec![cond("creator", Operator::DoesNotContain, "li")], DEFAULT_OPTIONS),
            (vec![cond("creator", Operator::Contains, "Müller")], DEFAULT_OPTIONS),
            // Child-item alias `ch` prefilter under includeParentsAndChildren
            (vec![cond("anyField", Operator::Contains, "EQATT001")], lift_opts),
            (vec![cond("anyField", Operator::Contains, "50%")], lift_opts),
            (vec![cond("anyField", Operator::Contains, "ml")], lift_opts),
            // Standalone notes (`note_pred`)
            (vec![cond("note", Operator::Contains, "ml")], DEFAULT_OPTIONS),
            (vec![cond("note", Operator::Contains, "ml")], top_opts),
            (vec![cond("note", Operator::Contains, "100%")], top_opts),
            (vec![cond("note", Operator::Contains, "a_b")], top_opts),
            (vec![cond("note", Operator::Contains, "Café")], top_opts),
            (vec![cond("note", Operator::DoesNotContain, "ml")], top_opts),
            // Date operators on `date` (year_fallback = true -> zn_iso_date_fb)
            (vec![cond("date", Operator::Is, "2020-05-01")], DEFAULT_OPTIONS),
            (vec![cond("date", Operator::Is, "2020")], DEFAULT_OPTIONS),
            (vec![cond("date", Operator::IsNot, "2020")], DEFAULT_OPTIONS),
            (vec![cond("date", Operator::IsBefore, "2021-01-01")], DEFAULT_OPTIONS),
            (vec![cond("date", Operator::IsAfter, "2021-06")], DEFAULT_OPTIONS),
            (vec![cond("date", Operator::IsInTheLast, "7 days")], DEFAULT_OPTIONS),
            // Date operators on `filingDate` (year_fallback = false -> zn_iso_date)
            (vec![cond("filingDate", Operator::Is, "2020")], DEFAULT_OPTIONS),
            (vec![cond("filingDate", Operator::Is, "2021-07")], DEFAULT_OPTIONS),
            (vec![cond("filingDate", Operator::IsNot, "2020")], DEFAULT_OPTIONS),
            (vec![cond("filingDate", Operator::IsBefore, "2021")], DEFAULT_OPTIONS),
            (vec![cond("filingDate", Operator::IsAfter, "2020-12-31")], DEFAULT_OPTIONS),
            (vec![cond("filingDate", Operator::IsInTheLast, "10 years")], DEFAULT_OPTIONS),
            // Compound ANY/ALL combining zn_icontains + zn_iso_date_fb
            (
                vec![
                    cond("anyField", Operator::Contains, "ml"),
                    cond("date", Operator::IsAfter, "2021-01-01"),
                ],
                any_opts,
            ),
        ];

        // Pass 1: with `quick_all` present; Pass 2: after `DROP TABLE quick_all` (unindexed DB).
        for phase in ["with_quick_all", "without_quick_all"] {
            if phase == "without_quick_all" {
                db.execute_batch("DROP TABLE IF EXISTS quick_all;").unwrap();
            }
            for (conditions, options) in &queries {
                let def = SearchDefinition {
                    conditions: conditions.clone(),
                    options: *options,
                };
                let fast = compile_search_inner(&db, &def, NOW_MS, Some(true)).unwrap();
                let pure = compile_search_inner(&db, &def, NOW_MS, Some(false)).unwrap();
                assert!(
                    !pure.sql.contains("zn_icontains") && !pure.sql.contains("zn_iso_date"),
                    "pure SQL path leaked custom function on {phase} {conditions:?}: {}",
                    pure.sql
                );
                let fast_keys = exec_compiled(&fast);
                let pure_keys = exec_compiled(&pure);
                assert_eq!(
                    fast_keys, pure_keys,
                    "result mismatch ({phase}) for {conditions:?} {options:?}\nfast={}\npure={}",
                    fast.sql, pure.sql
                );
            }

            // Specifically verify `item_tags`-only 2-char tag "ml" is found on EQ000002 in BOTH paths
            // and auto-detected `compile_search` emits `zn_icontains`.
            let ml_def = SearchDefinition {
                conditions: vec![cond("anyField", Operator::Contains, "ml")],
                options: DEFAULT_OPTIONS,
            };
            let auto_ml = compile_search(&db, &ml_def, NOW_MS).unwrap();
            assert!(
                auto_ml.sql.contains("zn_icontains("),
                "expected auto-detected zn_icontains on RusqliteBackend ({phase}): {}",
                auto_ml.sql
            );
            let ml_keys = exec_compiled(&auto_ml);
            assert!(
                ml_keys.contains(&"EQ000002".to_owned()),
                "item_tags-only 2-char tag must match EQ000002 ({phase}): {ml_keys:?}"
            );

            // Verify auto-detected date search emits `zn_iso_date_fb` / `zn_iso_date`.
            let date_def = SearchDefinition {
                conditions: vec![
                    cond("date", Operator::IsAfter, "2020"),
                    cond("filingDate", Operator::IsBefore, "2022"),
                ],
                options: DEFAULT_OPTIONS,
            };
            let auto_date = compile_search(&db, &date_def, NOW_MS).unwrap();
            assert!(
                auto_date.sql.contains("zn_iso_date_fb(") && auto_date.sql.contains("zn_iso_date("),
                "expected zn_iso_date_fb and zn_iso_date ({phase}): {}",
                auto_date.sql
            );
        }

        // Verify `compile_any_field_contains` (where `db: None`) stays pure SQL (WASM-safe).
        let mut params = Vec::new();
        let no_db_sql = compile_any_field_contains("ml", &mut params).unwrap();
        assert!(!no_db_sql.contains("zn_icontains"), "no_db_sql={no_db_sql}");
        assert!(no_db_sql.contains("LIKE"), "no_db_sql={no_db_sql}");
    }

    #[test]
    fn note_contains_matches_part_of_a_word_in_child_and_standalone_notes() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, note, parent) in [
            ("AAAAAAA1", "", None),
            ("BBBBBBB2", "<p>A neuroscience primer in C++</p>", Some("AAAAAAA1")),
            ("CCCCCCC3", "<p>neuroimaging</p>", None),
            ("DDDDDDD4", "<p>about c</p>", None),
            ("EEEEEEE5", "", None),
            ("FFFFFFF6", "<p>Un café on <b>deep</b> learning, about c</p>", Some("EEEEEEE5")),
        ] {
            let item_type = if note.is_empty() { "book" } else { "note" };
            insert_item(
                &db,
                json!({ "key": key, "itemType": item_type, "note": note, "parentItem": parent }),
                parent,
                0,
            );
        }
        rebuild_search_index(&db).unwrap();
        let run = |op, value| run_eval(&db, vec![cond("note", op, value)], DEFAULT_OPTIONS);
        for (value, with, without) in [
            ("neuro", k(&[1, 3]), k(&[4, 5])),
            ("cafe", k(&[5]), k(&[1, 3, 4])),
            ("café", k(&[5]), k(&[1, 3, 4])),
            ("deep learning", k(&[5]), k(&[1, 3, 4])),
            ("C++", k(&[1]), k(&[3, 4, 5])),
            ("+++", k(&[]), k(&[1, 3, 4, 5])),
        ] {
            assert_eq!(run(Operator::Contains, value), with, "contains {value}");
            assert_eq!(run(Operator::DoesNotContain, value), without, "does not contain {value}");
        }
    }

    #[test]
    fn a_full_date_does_not_match_a_year_alone() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        for (key, date) in [
            ("AAAAAAA1", "2026"),
            ("BBBBBBB2", "2026-03-28"),
            ("CCCCCCC3", "March 29, 2026"),
            ("DDDDDDD4", "2024"),
        ] {
            insert_item(
                &db,
                json!({ "key": key, "itemType": "book", "date": date }),
                None,
                0,
            );
        }
        let run = |op, value| run_eval(&db, vec![cond("date", op, value)], DEFAULT_OPTIONS);
        assert_eq!(run(Operator::Is, "2026-03-28"), k(&[2]));
        assert_eq!(run(Operator::IsNot, "2026-03-28"), k(&[1, 3, 4]));
        assert_eq!(run(Operator::Is, "2026-03-29"), k(&[3]));
        assert_eq!(run(Operator::Is, "2026-03"), k(&[2, 3]));
        assert_eq!(run(Operator::Is, "2026"), k(&[1, 2, 3]));
        // NOW_MS is 2026-03-31.
        assert_eq!(run(Operator::IsInTheLast, "7 days"), k(&[2, 3]));
        assert_eq!(run(Operator::IsInTheLast, "5 years"), k(&[1, 2, 3, 4]));
    }

    #[test]
    fn nested_groups_result_levels_emptiness_and_new_conditions() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();

        insert_item(
            &db,
            json!({
                "key": "ADVITEM1",
                "itemType": "journalArticle",
                "title": "Deep learning in oncology",
                "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
                "date": "2023-05-01",
                "tags": [{ "tag": "ml" }, { "tag": "imaging" }],
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "ADVITEM2",
                "itemType": "book",
                "title": "Deep learning handbook",
                "creators": [{ "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }],
                "date": "2021-01-01",
                "tags": [{ "tag": "reference" }],
            }),
            None,
            0,
        );
        insert_item(
            &db,
            json!({
                "key": "ADVITEM3",
                "itemType": "journalArticle",
                "title": "",
                "date": "2024-02-01",
            }),
            None,
            0,
        );

        // Child note on ADVITEM1
        insert_item(
            &db,
            json!({
                "key": "ADVNOTE1",
                "itemType": "note",
                "parentItem": "ADVITEM1",
                "note": "<p>Key survival takeaway</p>",
            }),
            Some("ADVITEM1"),
            0,
        );

        // Stored PDF on ADVITEM1 with lastRead + 2 annotations
        insert_item(
            &db,
            json!({
                "key": "ADVATT01",
                "itemType": "attachment",
                "title": "oncology.pdf",
                "parentItem": "ADVITEM1",
                "contentType": "application/pdf",
                "linkMode": "imported_file",
            }),
            Some("ADVITEM1"),
            0,
        );
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ADVATT01', 'imported_file', 'application/pdf', 'attachments:oncology.pdf')",
            &[],
        )
        .unwrap();
        db.execute(
            "INSERT INTO view_state(attachment_key, data) VALUES('ADVATT01', ?)",
            &[SqlValue::Text(
                json!({ "page": 4, "lastRead": "2026-03-20T10:00:00Z" }).to_string(),
            )],
        )
        .unwrap();
        db.execute(
            "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES('ADVANN01', 'ADVATT01', ?, '2026-03-20T10:00:00Z')",
            &[SqlValue::Text(
                json!({
                    "id": "ADVANN01",
                    "type": "highlight",
                    "color": "#ffd400",
                    "authorName": "Alice",
                    "text": "Important finding",
                    "comment": "Follow up",
                    "tags": [{ "tag": "review" }],
                })
                .to_string(),
            )],
        )
        .unwrap();
        db.execute(
            "INSERT INTO annotations(key, attachment_key, data, date_modified) VALUES('ADVANN02', 'ADVATT01', ?, '2026-03-21T10:00:00Z')",
            &[SqlValue::Text(
                json!({
                    "id": "ADVANN02",
                    "type": "underline",
                    "color": "#2ea8e5",
                    "authorName": "Bob",
                    "text": "Secondary point",
                })
                .to_string(),
            )],
        )
        .unwrap();

        // Linked PDF on ADVITEM2 (no view_state, no annotations)
        insert_item(
            &db,
            json!({
                "key": "ADVATT02",
                "itemType": "attachment",
                "title": "handbook.pdf",
                "parentItem": "ADVITEM2",
                "contentType": "application/pdf",
                "linkMode": "linked_file",
            }),
            Some("ADVITEM2"),
            0,
        );
        db.execute(
            "INSERT INTO attachments(item_key, link_mode, content_type, path) VALUES('ADVATT02', 'linked_file', 'application/pdf', '/tmp/handbook.pdf')",
            &[],
        )
        .unwrap();

        // 1. Nested condition groups: title contains "deep" AND (tag is "imaging" OR tag is "reference")
        let nested_def = SavedSearchDef {
            condition_tree: Some(ConditionGroup::all(vec![
                ConditionNode::Leaf(cond("title", Operator::Contains, "deep")),
                ConditionNode::Group(ConditionGroup::any(vec![
                    ConditionNode::Leaf(cond("tag", Operator::Is, "imaging")),
                    ConditionNode::Leaf(cond("tag", Operator::Is, "reference")),
                ])),
            ])),
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &nested_def, NOW_MS).unwrap(),
            vec!["ADVITEM1", "ADVITEM2"]
        );

        // 2. isEmpty / isNotEmpty on title, tag, note
        let empty_title = SavedSearchDef {
            conditions: vec![cond("title", Operator::IsEmpty, "")],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &empty_title, NOW_MS).unwrap(),
            vec!["ADVITEM3"]
        );
        let non_empty_title = SavedSearchDef {
            conditions: vec![cond("title", Operator::IsNotEmpty, "")],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &non_empty_title, NOW_MS).unwrap(),
            vec!["ADVITEM1", "ADVITEM2"]
        );
        let empty_tags = SavedSearchDef {
            conditions: vec![cond("tag", Operator::IsEmpty, "")],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &empty_tags, NOW_MS).unwrap(),
            vec!["ADVITEM3"]
        );
        let has_note = SavedSearchDef {
            conditions: vec![cond("note", Operator::IsNotEmpty, "")],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &has_note, NOW_MS).unwrap(),
            vec!["ADVITEM1"]
        );

        // 3. Annotation fields + Annotations result level with cross-level parent creator filter
        let ann_def = SavedSearchDef {
            result_level: SearchResultLevel::Annotations,
            conditions: vec![
                cond("creator", Operator::Contains, "Lovelace"),
                cond("annotationType", Operator::Is, "highlight"),
                cond("annotationColor", Operator::Is, "#ffd400"),
                cond("annotationAuthor", Operator::Is, "Alice"),
            ],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &ann_def, NOW_MS).unwrap(),
            vec!["ADVANN01"]
        );

        // 4. Attachments result level + storage type & lastRead
        let stored_att = SavedSearchDef {
            result_level: SearchResultLevel::Attachments,
            conditions: vec![
                cond("attachmentStorageType", Operator::Is, "stored"),
                cond("attachmentLastRead", Operator::IsInTheLast, "30 days"),
            ],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &stored_att, NOW_MS).unwrap(),
            vec!["ADVATT01"]
        );
        let linked_att = SavedSearchDef {
            result_level: SearchResultLevel::Attachments,
            conditions: vec![
                cond("attachmentStorageType", Operator::Is, "linked"),
                cond("attachmentLastRead", Operator::IsEmpty, ""),
            ],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &linked_att, NOW_MS).unwrap(),
            vec!["ADVATT02"]
        );

        // 5. Notes result level with cross-level parent filter
        let notes_def = SavedSearchDef {
            result_level: SearchResultLevel::Notes,
            conditions: vec![
                cond("creator", Operator::Contains, "Lovelace"),
                cond("note", Operator::Contains, "survival"),
            ],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &notes_def, NOW_MS).unwrap(),
            vec!["ADVNOTE1"]
        );

        // 6. Count filters
        let ann_gt = SavedSearchDef {
            conditions: vec![cond("annotationCount", Operator::IsGreaterThan, "1")],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &ann_gt, NOW_MS).unwrap(),
            vec!["ADVITEM1"]
        );
        let tag_eq_2 = SavedSearchDef {
            conditions: vec![cond("tagCount", Operator::Is, "2")],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &tag_eq_2, NOW_MS).unwrap(),
            vec!["ADVITEM1"]
        );
        let att_lt_1 = SavedSearchDef {
            conditions: vec![cond("attachmentCount", Operator::IsLessThan, "1")],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &att_lt_1, NOW_MS).unwrap(),
            vec!["ADVITEM3"]
        );
        let note_eq_1 = SavedSearchDef {
            conditions: vec![cond("noteCount", Operator::Is, "1")],
            ..Default::default()
        };
        assert_eq!(
            execute_search_keys(&db, &note_eq_1, NOW_MS).unwrap(),
            vec!["ADVITEM1"]
        );

        // 7. Backward-compatible flat JSON loads into SavedSearchDef cleanly
        let flat_json = r#"{"conditions":[{"field":"title","operator":"contains","value":"handbook"}],"options":{"match":"all"}}"#;
        let parsed: SavedSearchDef = serde_json::from_str(flat_json).unwrap();
        assert!(parsed.condition_tree.is_none());
        assert_eq!(parsed.result_level, SearchResultLevel::TopLevelItems);
        assert_eq!(
            execute_search_keys(&db, &parsed, NOW_MS).unwrap(),
            vec!["ADVITEM2"]
        );
    }
}
