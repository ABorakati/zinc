//! Full Zotero condition catalogue for the Advanced Search / saved-search editor.
//!
//! Port of `gpui-ui/src/searches/conditions.ts` on top of the SQL engine's own field
//! resolution (`resolve_field` in `searches/eval.rs`): every base field, every schema
//! field under "More fields", the operators each kind of field accepts, and the typed
//! value options (item types, attachment file types, period units).

use std::sync::LazyLock;

use zn_base::schema::get_schema;

use crate::searches::eval::{operators_for_kind, resolve_field, FieldKind};
use crate::searches::types::{Operator, SearchCondition};

/// One condition field offered by the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    pub id: String,
    pub label: String,
    pub kind: FieldKind,
}

/// The 14 base fields, in Zotero's order.
pub const BASE_FIELDS: &[(&str, &str)] = &[
    ("title", "Title"),
    ("creator", "Creator"),
    ("year", "Year"),
    ("date", "Date"),
    ("dateAdded", "Date Added"),
    ("dateModified", "Date Modified"),
    ("publicationTitle", "Publication"),
    ("itemType", "Item Type"),
    ("tag", "Tag"),
    ("collection", "Collection"),
    ("note", "Note"),
    ("attachmentFileType", "Attachment File Type"),
    ("fulltextContent", "Attachment Content"),
    ("anyField", "All Fields & Tags"),
];

/// Values of the `attachmentFileType` field.
pub const FILE_TYPES: &[(&str, &str)] = &[
    ("pdf", "PDF"),
    ("image", "Image"),
    ("snapshot", "Web page snapshot"),
    ("epub", "EPUB"),
    ("audio", "Audio"),
    ("video", "Video"),
    ("document", "Document"),
];

/// Units of the `isInTheLast` operator ("3 months").
pub const PERIOD_UNITS: &[&str] = &["days", "weeks", "months", "years"];

/// The 14 base fields the editor lists first.
static BASE: LazyLock<Vec<FieldDef>> = LazyLock::new(|| {
    BASE_FIELDS
        .iter()
        .map(|(id, label)| make_field(id, label))
        .collect()
});

/// Every other schema field ("More fields"), sorted by label like Zotero does.
static MORE: LazyLock<Vec<FieldDef>> = LazyLock::new(|| {
    let mut out: Vec<FieldDef> = get_schema()
        .field_labels
        .iter()
        .filter(|(id, _)| {
            !BASE_FIELDS
                .iter()
                .any(|(base, _)| base.eq_ignore_ascii_case(id.as_str()))
        })
        .map(|(id, label)| make_field(id, label))
        .collect();
    out.sort_by(|a, b| {
        a.label
            .to_ascii_lowercase()
            .cmp(&b.label.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    out
});

fn make_field(id: &str, label: &str) -> FieldDef {
    FieldDef {
        id: id.to_owned(),
        label: label.to_owned(),
        kind: field_kind(id),
    }
}

/// The 14 base fields the editor lists first.
pub fn base_fields() -> &'static [FieldDef] {
    &BASE
}

/// Every other schema field ("More fields"), sorted by label like Zotero does.
pub fn more_fields() -> &'static [FieldDef] {
    &MORE
}

/// The kind of value a field holds (an unknown field is plain text).
pub fn field_kind(field: &str) -> FieldKind {
    resolve_field(field)
        .map(|spec| spec.kind)
        .unwrap_or(FieldKind::Text)
}

/// The label the editor shows for a field (the field name when the schema does not know it).
pub fn field_label(field: &str) -> String {
    let find = |list: &'static [FieldDef]| {
        list.iter()
            .find(|f| f.id.eq_ignore_ascii_case(field))
            .map(|f| f.label.clone())
    };
    match find(base_fields()).or_else(|| find(more_fields())) {
        Some(label) => label,
        None => field.to_owned(),
    }
}

/// Operators the editor offers for a field.
pub fn operators_for(field: &str) -> &'static [Operator] {
    operators_for_kind(field_kind(field))
}

/// The editor label of an operator (legacy UI names included).
pub fn operator_label(op: &str) -> &'static str {
    match op {
        "is" => "is",
        "isNot" => "is not",
        "contains" => "contains",
        "doesNotContain" => "does not contain",
        "beginsWith" | "startsWith" => "begins with",
        "isBefore" | "lessThan" => "is before",
        "isAfter" | "greaterThan" => "is after",
        "isInTheLast" => "is in the last",
        _ => "contains",
    }
}

/// The engine operator behind an editor operator name.
pub fn canonical_operator(op: &str) -> Option<Operator> {
    match op {
        "startsWith" => Some(Operator::BeginsWith),
        "greaterThan" => Some(Operator::IsAfter),
        "lessThan" => Some(Operator::IsBefore),
        other => Operator::parse(other),
    }
}

/// The first operator a kind of field accepts (a fresh row starts with it).
pub fn default_operator(field: &str) -> Operator {
    operators_for(field)
        .first()
        .copied()
        .unwrap_or(Operator::Contains)
}

/// A new empty condition for `field`.
pub fn blank_condition(field: &str) -> SearchCondition {
    SearchCondition {
        field: field.to_owned(),
        operator: default_operator(field),
        value: String::new(),
    }
}

/// The hint shown in the value box for a kind of field.
pub fn value_placeholder(kind: FieldKind, operator: Operator) -> &'static str {
    if operator == Operator::IsInTheLast {
        return "3 months";
    }
    match kind {
        FieldKind::ItemType => "Choose an item type",
        FieldKind::Collection => "Choose a collection",
        FieldKind::FileType => "Choose a file type",
        FieldKind::Date | FieldKind::Datetime => "YYYY-MM-DD",
        FieldKind::Year => "2020",
        FieldKind::Note | FieldKind::Fulltext => "words, \"phrases\", prefix*",
        FieldKind::Tag => "tag name",
        _ => "Match value…",
    }
}

/// Item types the `itemType` field offers, as (id, label).
pub fn item_types() -> Vec<(String, String)> {
    get_schema()
        .item_types
        .iter()
        .map(|t| (t.item_type.clone(), t.label.clone()))
        .collect()
}

/// Attachment file types the `attachmentFileType` field offers.
pub fn file_types() -> &'static [(&'static str, &'static str)] {
    FILE_TYPES
}

/// `"3 months"` -> (`"3"`, `"months"`); an unreadable period counts as months.
pub fn parse_period(value: &str) -> (String, &'static str) {
    let s = value.trim();
    let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, rest) = s.split_at(digits);
    let unit = rest.trim().to_ascii_lowercase();
    let unit = unit.strip_suffix('s').unwrap_or(&unit);
    let unit = match unit {
        "day" => "days",
        "week" => "weeks",
        "month" => "months",
        "year" => "years",
        _ => "months",
    };
    (n.to_owned(), unit)
}

/// `isInTheLast` value for a number of units.
pub fn period_value(n: &str, unit: &'static str) -> String {
    format!("{n} {unit}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_fields_cover_every_kind_the_editor_had() {
        assert_eq!(base_fields().len(), 14);
        assert_eq!(field_kind("dateAdded"), FieldKind::Datetime);
        assert_eq!(field_kind("creator"), FieldKind::Creator);
        assert_eq!(field_kind("attachmentFileType"), FieldKind::FileType);
    }

    #[test]
    fn more_fields_exclude_the_base_fields() {
        let more = more_fields();
        assert!(!more.is_empty());
        assert!(!more.iter().any(|f| f.id.eq_ignore_ascii_case("title")));
        assert_eq!(field_label("weirdField"), "weirdField");
    }

    #[test]
    fn operators_follow_the_field_kind() {
        assert_eq!(
            operators_for("collection"),
            &[Operator::Is, Operator::IsNot]
        );
        assert!(operators_for("date").contains(&Operator::IsInTheLast));
        assert!(operators_for("title").contains(&Operator::Contains));
        assert!(!operators_for("title").contains(&Operator::IsBefore));
    }

    #[test]
    fn legacy_operator_names_map_to_the_engine() {
        assert_eq!(canonical_operator("startsWith"), Some(Operator::BeginsWith));
        assert_eq!(canonical_operator("greaterThan"), Some(Operator::IsAfter));
        assert_eq!(canonical_operator("lessThan"), Some(Operator::IsBefore));
        assert_eq!(canonical_operator("bogus"), None);
    }

    #[test]
    fn periods_round_trip() {
        assert_eq!(parse_period("3 months"), ("3".to_owned(), "months"));
        assert_eq!(parse_period(" 12 week "), ("12".to_owned(), "weeks"));
        assert_eq!(parse_period(""), (String::new(), "months"));
        assert_eq!(period_value("4", "years"), "4 years");
    }
}
