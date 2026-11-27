use serde_json::Value;

use zn_base::error::CoreResult;

use super::export::{
    ExportItemInput, creator_family_given, get_base_map, is_single_field_creator, parse_export_items, parse_year,
    val_to_str,
};

const CREATOR_COLUMNS: &[&str] = &[
    "Editor",
    "Series Editor",
    "Translator",
    "Contributor",
    "Attorney Agent",
    "Book Author",
    "Cast Member",
    "Commenter",
    "Composer",
    "Cosponsor",
    "Counsel",
    "Interviewer",
    "Producer",
    "Recipient",
    "Reviewed Author",
    "Scriptwriter",
    "Words By",
    "Guest",
];

pub const CSV_COLUMNS: &[&str] = &[
    "Key",
    "Item Type",
    "Publication Year",
    "Author",
    "Title",
    "Publication Title",
    "ISBN",
    "ISSN",
    "DOI",
    "Url",
    "Abstract Note",
    "Date",
    "Date Added",
    "Date Modified",
    "Access Date",
    "Pages",
    "Num Pages",
    "Issue",
    "Volume",
    "Number Of Volumes",
    "Journal Abbreviation",
    "Short Title",
    "Series",
    "Series Number",
    "Series Text",
    "Series Title",
    "Publisher",
    "Place",
    "Language",
    "Rights",
    "Type",
    "Archive",
    "Archive Location",
    "Library Catalog",
    "Call Number",
    "Extra",
    "Notes",
    "File Attachments",
    "Link Attachments",
    "Manual Tags",
    "Automatic Tags",
    // CREATOR_COLUMNS
    "Editor",
    "Series Editor",
    "Translator",
    "Contributor",
    "Attorney Agent",
    "Book Author",
    "Cast Member",
    "Commenter",
    "Composer",
    "Cosponsor",
    "Counsel",
    "Interviewer",
    "Producer",
    "Recipient",
    "Reviewed Author",
    "Scriptwriter",
    "Words By",
    "Guest",
    // LATE_FIELD_COLUMNS
    "Number",
    "Edition",
    "Running Time",
    "Scale",
    "Medium",
    "Artwork Size",
    "Filing Date",
    "Application Number",
    "Assignee",
    "Issuing Authority",
    "Country",
    "Meeting Name",
    "Conference Name",
    "Court",
    "References",
    "Reporter",
    "Legal Status",
    "Priority Numbers",
    "Programming Language",
    "Version",
    "System",
    "Code",
    "Code Number",
    "Section",
    "Session",
    "Committee",
    "History",
    "Legislative Body",
];

fn camel(col: &str) -> String {
    let mut parts = col.split(' ');
    let first = parts.next().unwrap_or("");
    let mut out = first.to_ascii_lowercase();
    for p in parts {
        out.push_str(p);
    }
    out
}

fn field_name_for_col(col: &str) -> String {
    match col {
        "ISBN" => "ISBN".to_owned(),
        "ISSN" => "ISSN".to_owned(),
        "DOI" => "DOI".to_owned(),
        "Url" => "url".to_owned(),
        _ => camel(col),
    }
}

fn esc_csv(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for ch in v.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

fn creators_of(creators: &[serde_json::Map<String, Value>], types: &[&str]) -> String {
    let mut parts = Vec::new();
    for c in creators {
        let ct = c.get("creatorType").and_then(Value::as_str).unwrap_or("");
        if types.contains(&ct) {
            if is_single_field_creator(c) {
                parts.push(c.get("name").and_then(Value::as_str).unwrap_or("").trim().to_owned());
            } else {
                parts.push(creator_family_given(c));
            }
        }
    }
    parts.join("; ")
}

/// Coarse JSON-string API for `exportCsv` in `core/src/io/csv.ts`.
pub fn export_csv(items_json: &str) -> CoreResult<String> {
    let items = parse_export_items(items_json)?;
    Ok(export_csv_items(&items))
}

pub(crate) fn export_csv_items(items: &[ExportItemInput]) -> String {
    let mut rows: Vec<String> = Vec::with_capacity(items.len() + 1);
    rows.push(
        CSV_COLUMNS
            .iter()
            .map(|c| esc_csv(c))
            .collect::<Vec<_>>()
            .join(","),
    );

    for it in items {
        let d = &it.data;
        let creators: Vec<serde_json::Map<String, Value>> = d
            .get("creators")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(|v| v.as_object().cloned()).collect())
            .unwrap_or_default();

        let has_author = creators
            .iter()
            .any(|c| c.get("creatorType").and_then(Value::as_str) == Some("author"));
        let author_types: Vec<&str> = if has_author {
            vec!["author"]
        } else {
            creators
                .iter()
                .filter_map(|c| c.get("creatorType").and_then(Value::as_str))
                .filter(|ct| {
                    !matches!(
                        *ct,
                        "editor" | "seriesEditor" | "translator" | "bookAuthor" | "reviewedAuthor"
                    )
                })
                .collect()
        };

        let manual: Vec<&str> = it
            .tags
            .iter()
            .map(String::as_str)
            .filter(|t| !it.auto_tags.iter().any(|a| a == t))
            .collect();

        let mut cells: Vec<String> = Vec::with_capacity(CSV_COLUMNS.len());
        for &col in CSV_COLUMNS {
            let cell = match col {
                "Key" => val_to_str(d.get("key")),
                "Item Type" => val_to_str(d.get("itemType")),
                "Publication Year" => parse_year(d.get("date")).map(|y| y.to_string()).unwrap_or_default(),
                "Author" => creators_of(&creators, &author_types),
                "Title" => val_to_str(d.get("title")),
                "Notes" => it.notes.join("\n---\n"),
                "File Attachments" => it.files.join("; "),
                "Link Attachments" => it.links.join("; "),
                "Manual Tags" => manual.join("; "),
                "Automatic Tags" => it.auto_tags.join("; "),
                "Date Added" => val_to_str(d.get("dateAdded")),
                "Date Modified" => val_to_str(d.get("dateModified")),
                _ if CREATOR_COLUMNS.contains(&col) => {
                    let ct = camel(col);
                    creators_of(&creators, &[ct.as_str()])
                }
                _ => {
                    let field = field_name_for_col(col);
                    match d.get(&field) {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Number(n)) => n.to_string(),
                        _ => get_base_map(d, &field),
                    }
                }
            };
            cells.push(esc_csv(&cell));
        }
        rows.push(cells.join(","));
    }

    let mut out = rows.join("\r\n");
    out.push_str("\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_has_zotero_columns_and_rows() {
        let items = serde_json::json!([{
            "data": {
                "key": "KEY12345",
                "itemType": "journalArticle",
                "title": "Outcomes after \"liver\" transplantation",
                "creators": [
                    {"creatorType": "author", "firstName": "Jane", "lastName": "Smith"},
                    {"creatorType": "author", "firstName": "José", "lastName": "Müller-García"}
                ],
                "publicationTitle": "The Lancet",
                "journalAbbreviation": "Lancet",
                "volume": "383",
                "issue": "9",
                "pages": "100\u{2013}110",
                "date": "2023-11-02",
                "DOI": "10.1016/s0140-6736(23)00001-1",
                "url": "https://example.org/a",
                "abstractNote": "We studied 100% of patients.",
                "ISSN": "0140-6736",
                "language": "en"
            },
            "tags": ["liver", "transplant"],
            "autoTags": ["liver"],
            "notes": ["Hello note"]
        }]);
        let csv = export_csv(&items.to_string()).unwrap();
        let mut lines = csv.trim_end_matches("\r\n").split("\r\n");
        let head = lines.next().unwrap();
        let row = lines.next().unwrap();
        assert!(head.starts_with(
            "\"Key\",\"Item Type\",\"Publication Year\",\"Author\",\"Title\",\"Publication Title\",\"ISBN\",\"ISSN\",\"DOI\",\"Url\",\"Abstract Note\",\"Date\""
        ));
        assert!(row.contains("\"journalArticle\",\"2023\",\"Smith, Jane; Müller-García, José\""));
        assert!(row.contains("\"Outcomes after \"\"liver\"\" transplantation\""));
        assert!(row.contains("\"100\u{2013}110\""));
        assert!(row.contains("\"Hello note\""));
        assert!(row.contains("\"transplant\",\"liver\""));
    }

    #[test]
    fn csv_base_field_resolution_for_book_section() {
        let items = serde_json::json!([{
            "data": {
                "key": "BS1",
                "itemType": "bookSection",
                "title": "The spleen",
                "bookTitle": "Textbook of Surgery",
                "creators": [
                    {"creatorType": "author", "firstName": "Ann", "lastName": "Lee"},
                    {"creatorType": "editor", "firstName": "Bo", "lastName": "Kim"}
                ]
            },
            "tags": [],
            "notes": []
        }]);
        let csv = export_csv(&items.to_string()).unwrap();
        let row = csv.trim_end_matches("\r\n").split("\r\n").nth(1).unwrap();
        assert!(row.contains("\"Textbook of Surgery\""));
        assert!(row.contains("\"Kim, Bo\""));
    }
}
