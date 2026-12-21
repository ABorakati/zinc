//! Convert Zotero's stored annotation JSON to and from the reader's page-space model.

use serde_json::{Map, Value, json};

use crate::pdf_engine::{NormalizedRect, ReaderAnnotation};

fn page_dims(page: usize, sizes: &[(f32, f32)]) -> (f32, f32) {
    sizes.get(page).copied().unwrap_or((612.0, 792.0))
}

fn read_rect(value: &Value, width: f32, height: f32) -> Option<NormalizedRect> {
    let coords = value.as_array()?;
    if coords.len() < 4 {
        return None;
    }
    let x0 = coords[0].as_f64()? as f32 / width;
    let y0 = coords[1].as_f64()? as f32;
    let x1 = coords[2].as_f64()? as f32 / width;
    let y1 = coords[3].as_f64()? as f32;
    Some(NormalizedRect {
        x: x0.min(x1).clamp(0.0, 1.0),
        y: (1.0 - y0.max(y1) / height).clamp(0.0, 1.0),
        w: (x1 - x0).abs(),
        h: (y1 - y0).abs() / height,
    })
}

/// Convert a stored Zotero annotation into the reader's normalized page coordinates.
pub fn from_storage(value: &Value, sizes: &[(f32, f32)]) -> Option<ReaderAnnotation> {
    let id = value.get("id")?.as_str()?.to_owned();
    let annotation_type = value.get("type")?.as_str()?.to_owned();
    let position = value.get("position")?;
    let page_index = position.get("pageIndex")?.as_u64()? as usize;
    let (width, height) = page_dims(page_index, sizes);
    let rects = position
        .get("rects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|rect| read_rect(rect, width, height))
        .collect();
    let ink_paths = position
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .map(|path| {
            path.chunks_exact(2)
                .filter_map(|point| {
                    Some((
                        point.first()?.as_f64()? as f32 / width,
                        1.0 - point.get(1)?.as_f64()? as f32 / height,
                    ))
                })
                .collect::<Vec<_>>()
        })
        .filter(|path| !path.is_empty())
        .collect();
    let tags = value
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tag| {
            tag.as_str()
                .or_else(|| tag.get("name").and_then(Value::as_str))
                .map(str::to_owned)
        })
        .collect();
    Some(ReaderAnnotation {
        id,
        annotation_type,
        text: value.get("text").and_then(Value::as_str).map(str::to_owned),
        comment: value
            .get("comment")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        color: value
            .get("color")
            .and_then(Value::as_str)
            .unwrap_or("#ffd400")
            .to_owned(),
        page_index,
        rects,
        author_name: value
            .get("authorName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        tags,
        ink_paths,
    })
}

/// Update stored Zotero fields from the reader model while retaining unknown fields.
pub fn to_storage(
    annotation: &ReaderAnnotation,
    old: Option<&Value>,
    sizes: &[(f32, f32)],
) -> Value {
    let mut data = old
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(Map::new);
    let (width, height) = page_dims(annotation.page_index, sizes);
    data.insert("id".into(), json!(annotation.id));
    data.insert("type".into(), json!(annotation.annotation_type));
    data.insert("color".into(), json!(annotation.color));
    data.insert("text".into(), json!(annotation.text));
    data.insert("comment".into(), json!(annotation.comment));
    data.insert("authorName".into(), json!(annotation.author_name));
    let tags = annotation
        .tags
        .iter()
        .map(|name| {
            old.and_then(|row| row.get("tags"))
                .and_then(Value::as_array)
                .and_then(|items| {
                    items
                        .iter()
                        .find(|tag| tag.get("name").and_then(Value::as_str) == Some(name.as_str()))
                })
                .cloned()
                .unwrap_or_else(|| json!({"name": name}))
        })
        .collect::<Vec<_>>();
    data.insert("tags".into(), Value::Array(tags));
    let mut position = data
        .get("position")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    position.insert("pageIndex".into(), json!(annotation.page_index));
    if !annotation.rects.is_empty() {
        position.insert(
            "rects".into(),
            json!(
                annotation
                    .rects
                    .iter()
                    .map(|rect| [
                        rect.x * width,
                        (1.0 - rect.y - rect.h) * height,
                        (rect.x + rect.w) * width,
                        (1.0 - rect.y) * height,
                    ])
                    .collect::<Vec<_>>()
            ),
        );
    }
    if !annotation.ink_paths.is_empty() {
        position.insert(
            "paths".into(),
            json!(
                annotation
                    .ink_paths
                    .iter()
                    .map(|path| path
                        .iter()
                        .flat_map(|(x, y)| [x * width, (1.0 - y) * height])
                        .collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            ),
        );
    }
    let position = Value::Object(position);
    let moved = old.and_then(|row| row.get("position")) != Some(&position);
    data.insert("position".into(), position);
    if !moved {
        if let Some(sort_index) = old.and_then(|row| row.get("sortIndex")) {
            data.insert("sortIndex".into(), sort_index.clone());
        }
    }
    if moved || old.is_none() {
        data.insert(
            "sortIndex".into(),
            json!(format!(
                "{:05}|000000|{:05}",
                annotation.page_index,
                (annotation
                    .rects
                    .first()
                    .map(|rect| rect.y * 10000.0)
                    .unwrap_or(0.0) as u32)
            )),
        );
        data.insert(
            "pageLabel".into(),
            json!((annotation.page_index + 1).to_string()),
        );
    }
    Value::Object(data)
}
const DEFAULT_ANNOTATION_COLOR: &str = "#ffd400";

/// Validate an annotation color as strict `#RRGGBB` hex, falling back to
/// [`DEFAULT_ANNOTATION_COLOR`] so untrusted values cannot inject CSS into note HTML.
#[inline]
pub fn sanitize_annotation_hex_color(raw: &str) -> &str {
    let b = raw.as_bytes();
    if b.len() == 7 && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_hexdigit) {
        raw
    } else {
        DEFAULT_ANNOTATION_COLOR
    }
}

/// Render Zotero's child-note format for an explicit "Add note from annotations" action.
pub fn notes_html(annotations: &[ReaderAnnotation]) -> String {
    let mut ordered: Vec<&ReaderAnnotation> = annotations.iter().collect();
    ordered.sort_by(|left, right| {
        left.page_index.cmp(&right.page_index).then_with(|| {
            left.rects
                .first()
                .map_or(0.0, |rect| rect.y)
                .total_cmp(&right.rects.first().map_or(0.0, |rect| rect.y))
        })
    });
    let mut parts = String::from("<h1>Annotations</h1>");
    for annotation in ordered {
        let page = format!(" <span>(p. {})</span>", annotation.page_index + 1);
        if matches!(
            annotation.annotation_type.as_str(),
            "highlight" | "underline"
        ) && annotation
            .text
            .as_deref()
            .is_some_and(|text| !text.is_empty())
        {
            let text = escape_html(annotation.text.as_deref().unwrap_or_default());
            let comment = if annotation.comment.is_empty() {
                String::new()
            } else {
                format!(
                    " {}",
                    escape_html(&annotation.comment).replace('\n', "<br/>")
                )
            };
            parts.push_str(&format!(
                "<p><span style=\"background-color: {}80\">“{}”</span>{page}{comment}</p>",
                sanitize_annotation_hex_color(&annotation.color),
                text,
            ));
        } else if !annotation.comment.is_empty() {
            parts.push_str(&format!(
                "<p>{} {page}</p>",
                escape_html(&annotation.comment).replace('\n', "<br/>")
            ));
        }
    }
    format!("<div class=\"zotero-note znv1\">{parts}</div>")
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_highlight(color: &str) -> ReaderAnnotation {
        ReaderAnnotation {
            id: "A1".into(),
            annotation_type: "highlight".into(),
            text: Some("Quoted text".into()),
            comment: String::new(),
            color: color.into(),
            page_index: 0,
            rects: Vec::new(),
            author_name: String::new(),
            tags: Vec::new(),
            ink_paths: Vec::new(),
        }
    }

    #[test]
    fn sanitize_annotation_hex_color_validates_strict_rrggbb() {
        assert_eq!(sanitize_annotation_hex_color("#ffd400"), "#ffd400");
        assert_eq!(sanitize_annotation_hex_color("#A1B2c3"), "#A1B2c3");
        assert_eq!(sanitize_annotation_hex_color("#000000"), "#000000");
        assert_eq!(sanitize_annotation_hex_color("#FFFFFF"), "#FFFFFF");

        for bad in [
            "#ffd400; background-image: url(evil)",
            "red",
            "#fff",
            "#ffd40080",
            "ffd400",
            "#zzzzzz",
            "",
            "#ffd400\" onclick=\"alert(1)",
        ] {
            assert_eq!(
                sanitize_annotation_hex_color(bad),
                DEFAULT_ANNOTATION_COLOR,
                "expected invalid color {bad:?} to fall back to default"
            );
        }
    }

    #[test]
    fn notes_html_sanitizes_annotation_color_against_css_injection() {
        let valid = notes_html(&[sample_highlight("#A1B2c3")]);
        assert!(valid.contains("style=\"background-color: #A1B2c380\""));

        let evil = notes_html(&[sample_highlight("#ffd400; background-image: url(evil)")]);
        assert!(evil.contains("style=\"background-color: #ffd40080\""));
        assert!(!evil.contains("background-image"));
        assert!(!evil.contains("evil"));
    }
}
