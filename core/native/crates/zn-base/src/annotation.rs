//! The stored form of an annotation's tags, and who an annotation belongs to.
//!
//! The library keeps tags as Zotero's reader does: `{"name": …}`, with `"type": 1` for one that a program
//! gave. zotero.org calls the name `tag`. Zinc up to 0.10.3 stored tags from zotero.org in that form, and
//! tools can give plain strings, so everything here reads all three.

use std::borrow::Cow;

use serde_json::{Map, Value, json};

/// Why an annotation that belongs to the PDF file is not changed.
pub const PDF_MARK_LOCKED: &str = "This annotation is part of the PDF and can't be changed here.";

/// The name of a tag, in any of its forms.
pub fn tag_name(tag: &Value) -> Option<&str> {
    tag.as_str().or_else(|| tag.get("name").or_else(|| tag.get("tag"))?.as_str())
}

/// The names in `annotation.tags`.
pub fn tag_names(annotation: &Value) -> impl Iterator<Item = &str> {
    annotation.get("tags").and_then(Value::as_array).into_iter().flatten().filter_map(tag_name)
}

fn is_stored_form(tag: &Value) -> bool {
    tag.get("name").is_some_and(Value::is_string) && tag.get("tag").is_none()
}

fn is_automatic(tag: &Value) -> bool {
    tag.get("type").and_then(Value::as_i64) == Some(1)
}

/// A tag as the library stores it.
pub fn stored_tag(name: &str, automatic: bool) -> Value {
    if automatic { json!({ "name": name, "type": 1 }) } else { json!({ "name": name }) }
}

/// Brings the tags of `annotation` into the stored form.
pub fn store_tags(annotation: &mut Map<String, Value>) {
    let Some(Value::Array(tags)) = annotation.get_mut("tags") else { return };
    tags.retain_mut(|tag| {
        if !is_stored_form(tag) {
            let Some(name) = tag_name(tag) else { return false };
            *tag = stored_tag(name, is_automatic(tag));
        }
        true
    });
}

/// `annotation` with its tags in the stored form.
pub fn with_stored_tags(annotation: &Value) -> Cow<'_, Value> {
    let tags = annotation.get("tags").and_then(Value::as_array);
    if tags.is_none_or(|tags| tags.iter().all(is_stored_form)) {
        return Cow::Borrowed(annotation);
    }
    let mut annotation = annotation.clone();
    if let Some(annotation) = annotation.as_object_mut() {
        store_tags(annotation);
    }
    Cow::Owned(annotation)
}

/// The tags `names` for an annotation that had `old`: one that stays is still automatic if it was.
pub fn retag<'a>(old: Option<&Value>, names: impl IntoIterator<Item = &'a str>) -> Value {
    let old = old.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let tag = |name: &str| {
        let had = old.iter().find(|tag| tag_name(tag).is_some_and(|had| had.trim() == name));
        match had {
            Some(tag) if is_stored_form(tag) => tag.clone(),
            had => stored_tag(name, had.is_some_and(is_automatic)),
        }
    };
    names.into_iter().map(tag).collect()
}

/// The tags as zotero.org writes them. It refuses any other property.
pub fn tags_for_web(tags: Option<&Value>) -> Value {
    let tags = tags.and_then(Value::as_array).into_iter().flatten();
    tags.filter_map(|tag| {
        let name = tag_name(tag)?;
        Some(if is_automatic(tag) { json!({ "tag": name, "type": 1 }) } else { json!({ "tag": name }) })
    })
    .collect()
}

/// Whether the annotation is one of the PDF file itself, which Zotero lists but never changes or syncs.
pub fn is_pdf_mark(annotation: &Map<String, Value>) -> bool {
    annotation.get("isExternal").and_then(Value::as_bool) == Some(true)
}
