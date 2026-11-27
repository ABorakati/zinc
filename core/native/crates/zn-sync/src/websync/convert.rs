//! Shape differences between zotero-next's stored JSON and the Zotero Web API.
//!
//! Exact Rust port of `core/src/websync/convert.ts`.

use serde_json::{Map, Value};

/// Web API annotation item -> the reader JSON zotero-next stores (plus `parentItem`, which `apply_changes` expects).
pub fn annotation_from_remote(data: &Map<String, Value>) -> Map<String, Value> {
    let position = match data.get("annotationPosition") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| Value::Object(Map::new())),
        Some(Value::Null) | None => Value::Object(Map::new()),
        Some(other) => other.clone(),
    };

    let mut out = Map::new();
    if let Some(v) = data.get("key") {
        out.insert("id".to_owned(), v.clone());
    }
    if let Some(v) = data.get("annotationType") {
        out.insert("type".to_owned(), v.clone());
    }
    if let Some(v) = data.get("annotationColor") {
        out.insert("color".to_owned(), v.clone());
    }
    if let Some(v) = data.get("annotationSortIndex") {
        out.insert("sortIndex".to_owned(), v.clone());
    }
    out.insert("position".to_owned(), position);
    if let Some(v) = data.get("parentItem") {
        out.insert("parentItem".to_owned(), v.clone());
    }
    if let Some(v) = data.get("dateModified") {
        out.insert("dateModified".to_owned(), v.clone());
    }
    if let Some(v) = data.get("version") {
        out.insert("version".to_owned(), v.clone());
    }
    let tags = match data.get("tags") {
        Some(Value::Array(arr)) => Value::Array(arr.clone()),
        _ => Value::Array(Vec::new()),
    };
    out.insert("tags".to_owned(), tags);

    if let Some(Value::String(s)) = data.get("dateAdded") {
        out.insert("dateAdded".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = data.get("annotationText") {
        out.insert("text".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = data.get("annotationComment") {
        out.insert("comment".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = data.get("annotationPageLabel") {
        out.insert("pageLabel".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = data.get("annotationAuthorName") {
        out.insert("authorName".to_owned(), Value::String(s.clone()));
    }
    out
}

/// Reader annotation JSON (as in `annotations.data`, with `parentItem`) -> Web API annotation item.
pub fn annotation_to_remote(local: &Map<String, Value>, key: &str, parent: &str) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("key".to_owned(), Value::String(key.to_owned()));
    out.insert("itemType".to_owned(), Value::String("annotation".to_owned()));
    out.insert("parentItem".to_owned(), Value::String(parent.to_owned()));
    if let Some(v) = local.get("type") {
        out.insert("annotationType".to_owned(), v.clone());
    }
    if let Some(v) = local.get("color") {
        out.insert("annotationColor".to_owned(), v.clone());
    }
    if let Some(v) = local.get("sortIndex") {
        out.insert("annotationSortIndex".to_owned(), v.clone());
    }
    let pos_str = match local.get("position") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_owned()),
        None => "{}".to_owned(),
    };
    out.insert("annotationPosition".to_owned(), Value::String(pos_str));

    let tags = match local.get("tags") {
        Some(Value::Array(arr)) => Value::Array(arr.clone()),
        _ => Value::Array(Vec::new()),
    };
    out.insert("tags".to_owned(), tags);
    out.insert("relations".to_owned(), Value::Object(Map::new()));

    if let Some(Value::String(s)) = local.get("text") {
        out.insert("annotationText".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = local.get("comment") {
        out.insert("annotationComment".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = local.get("pageLabel") {
        out.insert("annotationPageLabel".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = local.get("authorName") {
        out.insert("annotationAuthorName".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = local.get("dateAdded") {
        out.insert("dateAdded".to_owned(), Value::String(s.clone()));
    }
    if let Some(Value::String(s)) = local.get("dateModified") {
        out.insert("dateModified".to_owned(), Value::String(s.clone()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn annotation_roundtrip_mapping() {
        let remote = json!({
            "key": "ANNOT001",
            "itemType": "annotation",
            "parentItem": "ATTACH01",
            "annotationType": "highlight",
            "annotationColor": "#ffd400",
            "annotationSortIndex": "00001|000000|00000",
            "annotationPosition": "{\"pageIndex\":0,\"rects\":[[1,2,3,4]]}",
            "annotationText": "quoted",
            "annotationComment": "note",
            "annotationPageLabel": "3",
            "annotationAuthorName": "Ada",
            "dateAdded": "2026-01-01T00:00:00Z",
            "dateModified": "2026-01-02T00:00:00Z",
            "version": 7,
            "tags": [{"tag": "t"}]
        });
        let local = annotation_from_remote(remote.as_object().unwrap());
        assert_eq!(local.get("id").and_then(Value::as_str), Some("ANNOT001"));
        assert_eq!(local.get("text").and_then(Value::as_str), Some("quoted"));
        assert_eq!(local.get("comment").and_then(Value::as_str), Some("note"));
        assert_eq!(local.get("pageLabel").and_then(Value::as_str), Some("3"));
        assert_eq!(local.get("authorName").and_then(Value::as_str), Some("Ada"));
        assert_eq!(local["position"]["pageIndex"], 0);

        let back = annotation_to_remote(&local, "ANNOT001", "ATTACH01");
        assert_eq!(back.get("itemType").and_then(Value::as_str), Some("annotation"));
        assert_eq!(back.get("parentItem").and_then(Value::as_str), Some("ATTACH01"));
        assert_eq!(back.get("annotationText").and_then(Value::as_str), Some("quoted"));
        assert_eq!(back.get("annotationColor").and_then(Value::as_str), Some("#ffd400"));
        assert_eq!(
            back.get("annotationPosition").and_then(Value::as_str),
            Some("{\"pageIndex\":0,\"rects\":[[1,2,3,4]]}")
        );
    }

    #[test]
    fn malformed_position_falls_back_to_empty_object() {
        let remote = json!({
            "key": "A1",
            "annotationType": "highlight",
            "annotationPosition": "{bad json",
            "parentItem": "ATT1"
        });
        let local = annotation_from_remote(remote.as_object().unwrap());
        assert_eq!(local["position"], json!({}));
        assert_eq!(local["tags"], json!([]));
    }
}
