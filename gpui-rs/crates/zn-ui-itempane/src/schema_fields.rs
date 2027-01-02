//! Schema-driven parts of the Info, Collections and Tags sections: the fields each item type has
//! (in Zotero's order), the plan for changing an item's type, and the collections an item can still be added to.
//!
//! These are plain functions over the Zotero schema and library data, so they can be tested
//! without a window.

use std::collections::HashMap;

use serde_json::{Map, Value};
use zn_base::schema::{convert_item_type, get_schema};
use zn_ui_state::Collection;

use crate::util::normalize_doi;

/// Fields that have a place of their own in the pane (or none) and so are not Info rows.
const HIDDEN_FIELDS: &[&str] = &[
    "abstractNote",
    "dateAdded",
    "dateModified",
    "itemType",
    "creators",
    "citationKey",
];

/// Item types whose type cannot be changed from the Info section.
const FIXED_TYPES: &[&str] = &["attachment", "note", "annotation"];

/// Rows for an item type the schema does not know (an item type from a newer Zotero).
const FALLBACK_FIELDS: &[(&str, &str)] = &[
    ("title", "Title"),
    ("publicationTitle", "Publication"),
    ("date", "Date"),
    ("DOI", "DOI"),
    ("url", "URL"),
    ("extra", "Extra"),
];

/// Most collections the "Add to collection" picker lists at once.
pub const COLLECTION_CHOICE_LIMIT: usize = 50;

/// How a field is edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldEditor {
    /// One line of text.
    Text,
    /// Several lines (Shift+Enter adds a line, Enter saves).
    Multiline,
    /// Day, month and year, or one line of text.
    Date,
    /// One line of text with a button that opens the DOI on the web.
    Doi,
    /// One line of text with a button that opens the address on the web.
    Url,
}

impl FieldEditor {
    pub fn of(field: &str) -> Self {
        match field {
            "extra" => Self::Multiline,
            "date" | "dateDecided" | "dateEnacted" | "filingDate" | "issueDate" | "originalDate" | "priorityDate" => {
                Self::Date
            }
            "DOI" => Self::Doi,
            "url" => Self::Url,
            _ => Self::Text,
        }
    }
}

/// One row of the Info section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoField {
    /// Zotero field name, as stored in the item (`publicationTitle`, `bookTitle`, ...).
    pub field: String,
    /// What the row is called (`Publication`, `Book Title`, ...).
    pub label: String,
    /// The general field this one stands for, when it has one (`bookTitle` -> `publicationTitle`).
    pub base_field: Option<String>,
    pub editor: FieldEditor,
}

impl InfoField {
    fn new(field: &str, label: &str, base_field: Option<String>) -> Self {
        Self {
            field: field.to_owned(),
            label: label.to_owned(),
            base_field,
            editor: FieldEditor::of(field),
        }
    }

    /// Whether this row is the item's title: `title`, or the field a type uses in its place
    /// (`caseName` of a case, `nameOfAct` of a statute, `subject` of an email).
    pub fn is_title(&self) -> bool {
        self.field == "title" || self.base_field.as_deref() == Some("title")
    }
}

/// The Info rows of `item_type`, in the order Zotero lists them. The title comes first and Extra
/// last, even for a type that does not name them. Abstract, the creators, the citation key and the
/// dates added / modified are drawn by other parts of the pane and are not listed here.
pub fn info_fields(item_type: &str) -> Vec<InfoField> {
    let english = zn_i18n::is_english();
    let locale = if english {
        zn_i18n::SharedText::Static("")
    } else {
        zn_i18n::active_locale()
    };
    let resolve_label = |field: &str, default: &str| -> String {
        if english {
            default.to_owned()
        } else if locale.as_str().starts_with("qps-") {
            zn_i18n::pseudolocalize(default, zn_i18n::is_rtl())
        } else {
            zn_base::schema_l10n::field_label(&locale, field)
        }
    };
    let mut fields: Vec<InfoField> = match get_schema()
        .item_types
        .iter()
        .find(|t| t.item_type == item_type)
    {
        Some(t) => t
            .fields
            .iter()
            .filter(|f| !HIDDEN_FIELDS.contains(&f.field.as_str()))
            .map(|f| {
                let lbl = resolve_label(&f.field, &f.label);
                InfoField::new(&f.field, &lbl, f.base_field.clone())
            })
            .collect(),
        None => FALLBACK_FIELDS
            .iter()
            .map(|(field, label)| {
                let lbl = resolve_label(field, label);
                InfoField::new(field, &lbl, None)
            })
            .collect(),
    };
    if !fields.iter().any(InfoField::is_title) {
        let lbl = resolve_label("title", "Title");
        fields.insert(0, InfoField::new("title", &lbl, None));
    }
    if !fields.iter().any(|f| f.field == "extra") {
        let lbl = resolve_label("extra", "Extra");
        fields.push(InfoField::new("extra", &lbl, None));
    }
    fields
}

/// What an item type is called (`journalArticle` -> `Journal Article`); the id when unknown.
pub fn item_type_display(item_type: &str) -> String {
    if !zn_i18n::is_english() {
        let locale = zn_i18n::active_locale();
        if locale.as_str().starts_with("qps-") {
            let en = get_schema()
                .item_types
                .iter()
                .find(|t| t.item_type == item_type)
                .map_or_else(|| item_type.to_owned(), |t| t.label.clone());
            return zn_i18n::pseudolocalize(&en, zn_i18n::is_rtl());
        }
        return zn_base::schema_l10n::item_type_label(&locale, item_type);
    }
    get_schema()
        .item_types
        .iter()
        .find(|t| t.item_type == item_type)
        .map_or_else(|| item_type.to_owned(), |t| t.label.clone())
}

/// Whether the Info section lets the user change this item type (notes and attachments stay what
/// they are).
pub fn item_type_changeable(item_type: &str) -> bool {
    !item_type.is_empty() && !FIXED_TYPES.contains(&item_type)
}

/// Item types the user can choose, `(id, label)`, sorted by label. The item's own type is always
/// listed, even when it is one the user cannot pick.
pub fn item_type_options(current: &str) -> Vec<(String, String)> {
    let english = zn_i18n::is_english();
    let locale = if english {
        zn_i18n::SharedText::Static("")
    } else {
        zn_i18n::active_locale()
    };
    let mut options: Vec<(String, String)> = get_schema()
        .item_types
        .iter()
        .filter(|t| !FIXED_TYPES.contains(&t.item_type.as_str()))
        .map(|t| {
            let label = if english {
                t.label.clone()
            } else if locale.as_str().starts_with("qps-") {
                zn_i18n::pseudolocalize(&t.label, zn_i18n::is_rtl())
            } else {
                zn_base::schema_l10n::item_type_label(&locale, &t.item_type)
            };
            (t.item_type.clone(), label)
        })
        .collect();
    options.sort_by_cached_key(|(_, label)| label.to_lowercase());
    if !current.is_empty() && !options.iter().any(|(id, _)| id == current) {
        options.insert(0, (current.to_owned(), item_type_display(current)));
    }
    options
}

/// What changing an item to another type does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeChangePlan {
    pub from: String,
    pub to: String,
    /// What the new type is called.
    pub to_label: String,
    /// Names of the fields that hold text now and that the new type does not have: they are
    /// removed by the change.
    pub lost: Vec<String>,
}

/// Work out how to change the item whose data is `data` to `to`: which fields keep their text
/// (the same field, or the one the new type uses for the same purpose) and which are lost.
pub fn plan_item_type_change(
    data: &Map<String, Value>,
    to: &str,
) -> Result<TypeChangePlan, String> {
    let from = data
        .get("itemType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let (_, dropped) = convert_item_type(data, to).map_err(|e| e.to_string())?;
    let schema = get_schema();
    let from_def = schema.item_types.iter().find(|t| t.item_type == from);
    let lost = dropped
        .iter()
        .map(|field| {
            from_def
                .and_then(|t| t.fields.iter().find(|f| &f.field == field))
                .map(|f| f.label.clone())
                .or_else(|| schema.field_labels.get(field).cloned())
                .unwrap_or_else(|| field.clone())
        })
        .collect();
    Ok(TypeChangePlan {
        from,
        to: to.to_owned(),
        to_label: item_type_display(to),
        lost,
    })
}

/// The address a link button next to a field opens: the DOI's page, or the URL when it is a web
/// address. `None` when the field has no link or is empty.
pub fn field_link(field: &str, value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    match field {
        "DOI" => Some(format!("https://doi.org/{}", normalize_doi(value))),
        "url" => {
            let lower = value.to_ascii_lowercase();
            (lower.starts_with("http://") || lower.starts_with("https://"))
                .then(|| value.to_owned())
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Collections
// ---------------------------------------------------------------------------

/// A collection an item can be added to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionChoice {
    pub key: String,
    /// Names from the top-level collection down to this one.
    pub path: Vec<String>,
}

impl CollectionChoice {
    pub fn label(&self) -> String {
        self.path.join(" › ")
    }
}

fn collection_path_in(key: &str, by_key: &HashMap<&str, &Collection>) -> Vec<String> {
    let mut path = Vec::new();
    let mut cur = Some(key);
    // A parent loop in damaged data ends after a bounded number of steps.
    for _ in 0..32 {
        let Some(k) = cur else { break };
        match by_key.get(k) {
            Some(col) => {
                path.push(col.name.clone());
                cur = col.parent_key.as_deref();
            }
            None => {
                if path.is_empty() {
                    path.push(k.to_owned());
                }
                break;
            }
        }
    }
    path.reverse();
    path
}

/// The collections an item can still be added to: every collection it is not in whose full name
/// contains `query` (all of them when `query` is empty), sorted by name, at most `limit`.
pub fn collection_choices(
    all: &[Collection],
    mine: &[String],
    query: &str,
    limit: usize,
) -> Vec<CollectionChoice> {
    let needle = query.trim().to_lowercase();
    let by_key: HashMap<&str, &Collection> = all.iter().map(|c| (c.key.as_str(), c)).collect();
    let mut out: Vec<CollectionChoice> = all
        .iter()
        .filter(|c| !mine.iter().any(|m| m == &c.key))
        .map(|c| CollectionChoice {
            key: c.key.clone(),
            path: collection_path_in(&c.key, &by_key),
        })
        .filter(|c| needle.is_empty() || c.path.join(" ").to_lowercase().contains(&needle))
        .collect();
    out.sort_by_cached_key(|c| c.label().to_lowercase());
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn data(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    fn col(key: &str, name: &str, parent: Option<&str>) -> Collection {
        Collection {
            key: key.to_owned(),
            name: name.to_owned(),
            parent_key: parent.map(str::to_owned),
            item_count: 0,
            library_id: None,
        }
    }

    #[test]
    fn journal_article_rows_follow_zotero_and_skip_other_sections() {
        let names: Vec<String> = info_fields("journalArticle")
            .into_iter()
            .map(|f| f.field)
            .collect();
        assert_eq!(names.first().map(String::as_str), Some("title"));
        assert_eq!(names.last().map(String::as_str), Some("extra"));
        for f in [
            "publicationTitle",
            "volume",
            "issue",
            "pages",
            "date",
            "DOI",
        ] {
            assert!(names.iter().any(|n| n == f), "missing {f}");
        }
        for f in [
            "abstractNote",
            "creators",
            "itemType",
            "dateAdded",
            "citationKey",
        ] {
            assert!(!names.iter().any(|n| n == f), "{f} is not an Info row");
        }
        let pos = |f: &str| names.iter().position(|n| n == f).unwrap();
        assert!(pos("publicationTitle") < pos("volume"));
        assert!(pos("volume") < pos("issue"));
    }

    #[test]
    fn rows_differ_by_item_type_with_their_own_labels() {
        let section = info_fields("bookSection");
        let book_title = section.iter().find(|f| f.field == "bookTitle").unwrap();
        assert_eq!(book_title.label, "Book Title");
        assert_eq!(book_title.base_field.as_deref(), Some("publicationTitle"));
        assert!(section.iter().all(|f| f.field != "publicationTitle"));
        let book = info_fields("book");
        assert!(book.iter().any(|f| f.field == "ISBN"));
        assert!(book.iter().any(|f| f.field == "publisher"));
    }

    #[test]
    fn a_type_that_names_its_title_differently_keeps_that_field_first() {
        let case = info_fields("case");
        assert_eq!(case[0].field, "caseName");
        assert!(case[0].is_title());
        assert!(case.iter().all(|f| f.field != "title"));
        assert_eq!(info_fields("email")[0].field, "subject");
        assert_eq!(info_fields("journalArticle")[0].field, "title");
    }

    #[test]
    fn editors_match_the_kind_of_field() {
        assert_eq!(FieldEditor::of("extra"), FieldEditor::Multiline);
        assert_eq!(FieldEditor::of("date"), FieldEditor::Date);
        assert_eq!(FieldEditor::of("issueDate"), FieldEditor::Date);
        // It also holds a time.
        assert_eq!(FieldEditor::of("accessDate"), FieldEditor::Text);
        assert_eq!(FieldEditor::of("DOI"), FieldEditor::Doi);
        assert_eq!(FieldEditor::of("url"), FieldEditor::Url);
        assert_eq!(FieldEditor::of("volume"), FieldEditor::Text);
    }

    #[test]
    fn item_type_options_are_sorted_and_leave_out_fixed_types() {
        let opts = item_type_options("journalArticle");
        assert!(opts
            .iter()
            .any(|(id, label)| id == "book" && label == "Book"));
        assert!(opts
            .iter()
            .all(|(id, _)| id != "note" && id != "attachment"));
        let labels: Vec<String> = opts.iter().map(|(_, l)| l.to_lowercase()).collect();
        let mut sorted = labels.clone();
        sorted.sort();
        assert_eq!(labels, sorted);
        assert_eq!(item_type_options("someNewType")[0].0, "someNewType");
        assert!(item_type_changeable("book"));
        assert!(!item_type_changeable("attachment"));
    }

    #[test]
    fn type_change_keeps_shared_and_base_fields_and_names_the_lost_ones() {
        let d = data(json!({
            "itemType": "journalArticle",
            "title": "T",
            "publicationTitle": "Journal of Tests",
            "volume": "3",
            "issue": "4",
            "pages": "1-9",
            "DOI": "10.1/x",
        }));
        let plan = plan_item_type_change(&d, "bookSection").unwrap();
        assert_eq!(plan.to_label, "Book Section");
        // publicationTitle -> bookTitle (same base field); volume, pages and DOI exist on both.
        assert_eq!(plan.lost, vec!["Issue".to_owned()]);

        let preprint = plan_item_type_change(&d, "preprint").unwrap();
        for lost in ["Publication", "Volume", "Issue", "Pages"] {
            assert!(preprint.lost.iter().any(|l| l == lost), "{lost} is lost");
        }
        assert!(!preprint.lost.iter().any(|l| l == "DOI"));

        let empty = data(json!({ "itemType": "journalArticle", "title": "T", "issue": "" }));
        assert!(plan_item_type_change(&empty, "book")
            .unwrap()
            .lost
            .is_empty());
        assert!(plan_item_type_change(&d, "attachment").is_err());
    }

    #[test]
    fn links_open_the_doi_page_or_a_web_address() {
        assert_eq!(
            field_link("DOI", "doi:10.1000/abc").as_deref(),
            Some("https://doi.org/10.1000/abc")
        );
        assert_eq!(
            field_link("url", " https://example.org/a ").as_deref(),
            Some("https://example.org/a")
        );
        assert_eq!(field_link("url", "ftp://example.org"), None);
        assert_eq!(field_link("DOI", ""), None);
        assert_eq!(field_link("title", "https://example.org"), None);
    }

    #[test]
    fn collection_choices_skip_membership_and_match_the_full_path() {
        let all = vec![
            col("A", "Reading", None),
            col("B", "Methods", Some("A")),
            col("C", "Thesis", None),
        ];
        let mine = vec!["C".to_owned()];
        let all_choices = collection_choices(&all, &mine, "", 50);
        let keys: Vec<&str> = all_choices.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, vec!["A", "B"]);
        assert_eq!(all_choices[1].label(), "Reading › Methods");
        let by_parent = collection_choices(&all, &mine, "reading meth", 50);
        assert_eq!(by_parent.len(), 1);
        assert_eq!(by_parent[0].key, "B");
        assert!(collection_choices(&all, &mine, "thesis", 50).is_empty());
        assert_eq!(collection_choices(&all, &[], "", 1).len(), 1);
    }
}
