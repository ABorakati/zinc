//! Convert Zotero's stored annotation JSON to and from the reader's page-space model.
//!
//! Stored positions are in the page's own PDF coordinates (points from the bottom left, before
//! `/Rotate`). The reader works in fractions of the page as it is shown (cropped and rotated,
//! from the top left). [`PageSpace`] is the one place that converts between the two.

use std::collections::HashMap;

use hayro::kurbo::{Affine, Point};
use serde_json::{Map, Value, json};
use zn_base::annotation::{retag, tag_names};

use crate::pdf_engine::{NormalizedRect, ReaderAnnotation};

/// Smallest side, as a fraction of the page, a stored rectangle is shown with.
const MIN_SIDE: f32 = 0.008;

/// How one page's PDF coordinates map to the page as shown.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PageSpace {
    /// PDF coordinates to shown points with a top-left origin.
    to_shown: Affine,
    width: f64,
    height: f64,
}

impl PageSpace {
    /// `to_shown` is the renderer's initial transform for the page; `width` and `height` are its
    /// shown size in points.
    pub(crate) fn new(to_shown: Affine, width: f32, height: f32) -> Self {
        Self {
            to_shown,
            width: f64::from(width.max(1.0)),
            height: f64::from(height.max(1.0)),
        }
    }

    /// An uncropped, unrotated page of this size.
    pub(crate) fn upright(width: f32, height: f32) -> Self {
        let flip = Affine::new([1.0, 0.0, 0.0, -1.0, 0.0, f64::from(height)]);
        Self::new(flip, width, height)
    }

    fn normalized_point(&self, x: f64, y: f64) -> (f32, f32) {
        let point = self.to_shown * Point::new(x, y);
        (
            (point.x / self.width) as f32,
            (point.y / self.height) as f32,
        )
    }

    /// The PDF coordinates of a point given in fractions of the shown page.
    pub(crate) fn user_point(&self, x: f32, y: f32) -> (f64, f64) {
        let shown = Point::new(f64::from(x) * self.width, f64::from(y) * self.height);
        let point = self.to_shown.inverse() * shown;
        // Zotero stores three decimals.
        let round = |v: f64| (v * 1000.0).round() / 1000.0;
        (round(point.x), round(point.y))
    }

    fn normalized_rect(&self, [x0, y0, x1, y1]: [f64; 4]) -> NormalizedRect {
        let (ax, ay) = self.normalized_point(x0, y0);
        let (bx, by) = self.normalized_point(x1, y1);
        NormalizedRect {
            x: ax.min(bx).clamp(0.0, 1.0),
            y: ay.min(by).clamp(0.0, 1.0),
            w: (bx - ax).abs().max(MIN_SIDE),
            h: (by - ay).abs().max(MIN_SIDE),
        }
    }

    /// The PDF rectangle `[x0, y0, x1, y1]` of a rectangle on the shown page.
    pub(crate) fn user_rect(&self, rect: NormalizedRect) -> [f64; 4] {
        let (ax, ay) = self.user_point(rect.x, rect.y);
        let (bx, by) = self.user_point(rect.x + rect.w, rect.y + rect.h);
        [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
    }
}

fn page_space(page: usize, pages: &[PageSpace]) -> PageSpace {
    pages
        .get(page)
        .copied()
        .unwrap_or_else(|| PageSpace::upright(612.0, 792.0))
}

/// The coordinates the row of annotation `id` is in. Highlights Zinc made before it stored PDF
/// coordinates (ids `USER_…`) hold the shown page's: points from its bottom left, after
/// cropping and `/Rotate`. Reading them as such keeps them where the user put them.
fn row_space(id: &str, page: usize, pages: &[PageSpace]) -> PageSpace {
    let space = page_space(page, pages);
    if id.starts_with("USER_") {
        PageSpace::upright(space.width as f32, space.height as f32)
    } else {
        space
    }
}

fn read_rect(value: &Value, space: &PageSpace) -> Option<NormalizedRect> {
    let coords = value.as_array()?;
    if coords.len() < 4 {
        return None;
    }
    Some(space.normalized_rect([
        coords[0].as_f64()?,
        coords[1].as_f64()?,
        coords[2].as_f64()?,
        coords[3].as_f64()?,
    ]))
}

/// The page a stored row sits on.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn row_page(row: &Value) -> Option<usize> {
    let page = row.get("position")?.get("pageIndex")?.as_u64()?;
    usize::try_from(page).ok()
}

/// Move a stored row to another page of the same document, after pages were removed. Its
/// coordinates are the page's own, so they stay.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn set_row_page(row: &mut Value, page: usize) {
    if let Some(position) = row.get_mut("position").and_then(Value::as_object_mut) {
        position.insert("pageIndex".into(), json!(page));
    }
    let sort_index = row
        .get("sortIndex")
        .and_then(Value::as_str)
        .and_then(|index| index.split_once('|'))
        .map(|(_, rest)| format!("{page:05}|{rest}"));
    if let (Some(sort_index), Some(data)) = (sort_index, row.as_object_mut()) {
        data.insert("sortIndex".into(), json!(sort_index));
    }
}

/// Convert a stored Zotero annotation into the reader's normalized page coordinates.
pub(crate) fn from_storage(value: &Value, pages: &[PageSpace]) -> Option<ReaderAnnotation> {
    let id = value.get("id")?.as_str()?.to_owned();
    let annotation_type = value.get("type")?.as_str()?.to_owned();
    let position = value.get("position")?;
    let page_index = position.get("pageIndex")?.as_u64()? as usize;
    let space = row_space(&id, page_index, pages);
    let rects = position
        .get("rects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|rect| read_rect(rect, &space))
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
                    Some(space.normalized_point(
                        point.first()?.as_f64()?,
                        point.get(1)?.as_f64()?,
                    ))
                })
                .collect::<Vec<_>>()
        })
        .filter(|path| !path.is_empty())
        .collect();
    let tags = tag_names(value)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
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
            .filter(|color| !color.trim().is_empty())
            .unwrap_or(DEFAULT_ANNOTATION_COLOR)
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
///
/// The stored position and sort index are replaced only when the reader changed the geometry,
/// and a stored page label is never replaced.
#[cfg(test)]
pub(crate) fn to_storage(
    annotation: &ReaderAnnotation,
    old: Option<&Value>,
    pages: &[PageSpace],
) -> Value {
    to_storage_with_labels(annotation, old, pages, &[])
}

/// Like [`to_storage`], using the PDF's printed `/PageLabels` entry for new annotations when
/// available before falling back to the 1-based file page number. An existing stored
/// `pageLabel` is never overwritten.
pub(crate) fn to_storage_with_labels(
    annotation: &ReaderAnnotation,
    old: Option<&Value>,
    pages: &[PageSpace],
    page_labels: &[Option<String>],
) -> Value {
    let mut data = old
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(Map::new);
    let unmoved = old
        .and_then(|row| from_storage(row, pages))
        .is_some_and(|old| {
            old.page_index == annotation.page_index
                && old.rects == annotation.rects
                && old.ink_paths == annotation.ink_paths
        });
    data.insert("id".into(), json!(annotation.id));
    data.insert("type".into(), json!(annotation.annotation_type));
    data.insert("color".into(), json!(annotation.color));
    data.insert("text".into(), json!(annotation.text));
    data.insert("comment".into(), json!(annotation.comment));
    data.insert("authorName".into(), json!(annotation.author_name));
    let tags = retag(data.get("tags"), annotation.tags.iter().map(String::as_str));
    data.insert("tags".into(), tags);
    let sort_index = || {
        json!(format!(
            "{:05}|000000|{:05}",
            annotation.page_index,
            (annotation
                .rects
                .first()
                .map(|rect| rect.y * 10000.0)
                .unwrap_or(0.0) as u32)
        ))
    };
    if !unmoved {
        let space = row_space(&annotation.id, annotation.page_index, pages);
        let mut position = data
            .get("position")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        position.insert("pageIndex".into(), json!(annotation.page_index));
        if !annotation.rects.is_empty() {
            let rects: Vec<[f64; 4]> = annotation
                .rects
                .iter()
                .map(|rect| space.user_rect(*rect))
                .collect();
            position.insert("rects".into(), json!(rects));
        }
        if !annotation.ink_paths.is_empty() {
            let paths: Vec<Vec<f64>> = annotation
                .ink_paths
                .iter()
                .map(|path| {
                    path.iter()
                        .flat_map(|&(x, y)| <[f64; 2]>::from(space.user_point(x, y)))
                        .collect()
                })
                .collect();
            position.insert("paths".into(), json!(paths));
        }
        data.insert("position".into(), Value::Object(position));
        data.insert("sortIndex".into(), sort_index());
    }
    data.entry("sortIndex").or_insert_with(sort_index);
    let default_page_label = || {
        page_labels
            .get(annotation.page_index)
            .and_then(Option::as_deref)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| (annotation.page_index + 1).to_string())
    };
    data.entry("pageLabel")
        .or_insert_with(|| json!(default_page_label()));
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
    notes_html_with_labels(annotations, &[], &HashMap::new())
}

/// Like [`notes_html`], preferring each annotation's stored `pageLabel` over PDF `/PageLabels`
/// and falling back to the 1-based file page number.
pub(crate) fn notes_html_with_labels(
    annotations: &[ReaderAnnotation],
    page_labels: &[Option<String>],
    stored_labels: &HashMap<String, String>,
) -> String {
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
        let label = stored_labels
            .get(&annotation.id)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                page_labels
                    .get(annotation.page_index)
                    .and_then(Option::as_deref)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(escape_html)
            .unwrap_or_else(|| (annotation.page_index + 1).to_string());
        let page = format!(" <span>(p. {label})</span>");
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
    fn highlights_from_before_pdf_coordinates_stay_where_they_were_made() {
        // A page whose crop box starts at (100, 100).
        let cropped = [PageSpace::new(
            Affine::new([1.0, 0.0, 0.0, -1.0, -100.0, 700.0]),
            400.0,
            600.0,
        )];
        let row = |id: &str| {
            json!({
                "id": id,
                "type": "highlight",
                "position": {"pageIndex": 0, "rects": [[100.0, 480.0, 300.0, 510.0]]},
            })
        };
        let old = from_storage(&row("USER_ANN_1"), &cropped).expect("legacy row");
        assert_eq!(old.rects[0].x, 0.25);
        assert_eq!(old.rects[0].y, 0.15);
        let zotero = from_storage(&row("ZOTERO01"), &cropped).expect("Zotero row");
        assert_eq!(zotero.rects[0].x, 0.0);
        assert!((zotero.rects[0].y - 190.0 / 600.0).abs() < 1e-6);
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

    #[test]
    fn new_annotation_and_notes_html_use_pdf_printed_page_labels() {
        let mut ann = sample_highlight("#ffd400");
        ann.page_index = 1;
        let labels = vec![Some("Cover".to_owned()), Some("iv".to_owned()), None];

        let created = to_storage_with_labels(&ann, None, &[], &labels);
        assert_eq!(created["pageLabel"], "iv");

        // An existing stored pageLabel is never overwritten on edit.
        let edited = to_storage_with_labels(&ann, Some(&json!({ "pageLabel": "327" })), &[], &labels);
        assert_eq!(edited["pageLabel"], "327");

        // Pages without a printed label fall back to the 1-based file page number.
        ann.page_index = 2;
        let fallback = to_storage_with_labels(&ann, None, &[], &labels);
        assert_eq!(fallback["pageLabel"], "3");

        ann.page_index = 1;
        let html = notes_html_with_labels(&[ann.clone()], &labels, &HashMap::new());
        assert!(html.contains("(p. iv)"), "expected printed page label: {html}");

        // A stored custom pageLabel takes precedence over the document's /PageLabels.
        let mut stored = HashMap::new();
        stored.insert(ann.id.clone(), "327".to_owned());
        let html_stored = notes_html_with_labels(&[ann], &labels, &stored);
        assert!(
            html_stored.contains("(p. 327)"),
            "expected stored pageLabel to win: {html_stored}"
        );
    }
}
