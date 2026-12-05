#![forbid(unsafe_code)]

//! Pure-Rust PDF annotation reader and incremental-update writer for Zinc.
//!
//! Reads and writes Zotero/Zinc-compatible PDF annotations (`/Highlight`,
//! `/Underline`, `/StrikeOut`, `/Text`, `/Square`, `/FreeText`, `/Ink`) without
//! external C/JS runtimes, suitable for both native N-API and
//! `wasm32-unknown-unknown` builds.

pub mod read;
pub mod write;

use serde::{Deserialize, Deserializer, Serialize};
use zn_base::error::{CoreError, CoreResult};

/// Position of an annotation on a PDF page, matching Zinc/Zotero's reader JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationPosition {
    pub page_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rects: Option<Vec<[f64; 4]>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<Vec<f64>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f64>,
}

/// Annotation record matching Zinc/Zotero's reader & Zotero item JSON schemas.
///
/// Serializes using Zinc's canonical reader field names (`id`, `type`, `text`,
/// `comment`, `color`, `pageLabel`, `sortIndex`, `position`, `authorName`,
/// `dateModified`, `tags`) and accepts both reader field names and Zotero Web
/// API aliases (`key`, `annotationType`, `annotationText`, `annotationComment`,
/// `annotationColor`, `annotationPageLabel`, `annotationSortIndex`,
/// `annotationPosition`, `annotationAuthorName`) when deserializing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfAnnotation {
    #[serde(default, alias = "key", deserialize_with = "deserialize_string_or_null")]
    pub id: String,
    #[serde(rename = "type", alias = "annotationType")]
    pub annotation_type: String,
    #[serde(
        default,
        alias = "annotationText",
        skip_serializing_if = "Option::is_none"
    )]
    pub text: Option<String>,
    #[serde(
        default,
        alias = "annotationComment",
        deserialize_with = "deserialize_string_or_null"
    )]
    pub comment: String,
    #[serde(
        default,
        alias = "annotationColor",
        deserialize_with = "deserialize_string_or_null"
    )]
    pub color: String,
    #[serde(
        default,
        alias = "annotationPageLabel",
        skip_serializing_if = "Option::is_none"
    )]
    pub page_label: Option<String>,
    #[serde(
        default,
        alias = "annotationSortIndex",
        skip_serializing_if = "Option::is_none"
    )]
    pub sort_index: Option<String>,
    #[serde(alias = "annotationPosition", deserialize_with = "deserialize_position")]
    pub position: AnnotationPosition,
    #[serde(
        default,
        alias = "annotationAuthorName",
        deserialize_with = "deserialize_string_or_null"
    )]
    pub author_name: String,
    #[serde(default, deserialize_with = "deserialize_string_or_null")]
    pub date_modified: String,
    #[serde(default, deserialize_with = "deserialize_tags")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transferable: Option<bool>,
}

/// Output of reading annotations from a PDF file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportAnnotationsResult {
    pub annotations: Vec<PdfAnnotation>,
    pub page_count: usize,
    pub has_any_annotations: bool,
}

/// Read all supported annotations from a PDF byte buffer.
pub fn read_pdf_annotations(pdf_bytes: &[u8]) -> CoreResult<Vec<PdfAnnotation>> {
    Ok(read::read_annotations_result(pdf_bytes)?.annotations)
}

/// Read annotations plus document metadata (`pageCount`, `hasAnyAnnotations`).
pub fn read_pdf_annotations_result(pdf_bytes: &[u8]) -> CoreResult<ImportAnnotationsResult> {
    read::read_annotations_result(pdf_bytes)
}

/// Coarse JSON entry point: read annotations and serialize [`ImportAnnotationsResult`].
pub fn read_pdf_annotations_json(pdf_bytes: &[u8]) -> CoreResult<String> {
    let result = read::read_annotations_result(pdf_bytes)?;
    Ok(serde_json::to_string(&result)?)
}

/// Append annotations to a PDF via an incremental update, preserving all original bytes.
pub fn write_pdf_annotations(
    pdf_bytes: &[u8],
    annotations: &[PdfAnnotation],
) -> CoreResult<Vec<u8>> {
    write::write_annotations(pdf_bytes, annotations)
}

/// Coarse JSON entry point: parse a JSON array (or `{"annotations": [...]}`) and
/// append the annotations to a PDF via an incremental update.
pub fn write_pdf_annotations_json(
    pdf_bytes: &[u8],
    annotations_json: &str,
) -> CoreResult<Vec<u8>> {
    let annotations = parse_annotations_json(annotations_json)?;
    write::write_annotations(pdf_bytes, &annotations)
}

fn parse_annotations_json(annotations_json: &str) -> CoreResult<Vec<PdfAnnotation>> {
    let value: serde_json::Value = serde_json::from_str(annotations_json)?;
    match value {
        serde_json::Value::Array(_) => Ok(serde_json::from_value(value)?),
        serde_json::Value::Object(mut map) => {
            if let Some(arr) = map.remove("annotations").or_else(|| map.remove("imported")) {
                Ok(serde_json::from_value(arr)?)
            } else {
                Err(CoreError::InvalidInput(
                    "expected a JSON array of annotations or an object with an 'annotations' array"
                        .to_owned(),
                ))
            }
        }
        _ => Err(CoreError::InvalidInput(
            "expected a JSON array of annotations".to_owned(),
        )),
    }
}

fn deserialize_string_or_null<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_position<'de, D>(deserializer: D) -> Result<AnnotationPosition, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PositionOrJson {
        Obj(AnnotationPosition),
        JsonStr(String),
    }

    match PositionOrJson::deserialize(deserializer)? {
        PositionOrJson::Obj(pos) => Ok(pos),
        PositionOrJson::JsonStr(raw) => {
            serde_json::from_str(&raw).map_err(serde::de::Error::custom)
        }
    }
}

fn deserialize_tags<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum TagEntry {
        Plain(String),
        Named { name: String },
        Tag { tag: String },
    }

    let entries = Option::<Vec<TagEntry>>::deserialize(deserializer)?.unwrap_or_default();
    Ok(entries
        .into_iter()
        .map(|entry| match entry {
            TagEntry::Plain(s) => s,
            TagEntry::Named { name } => name,
            TagEntry::Tag { tag } => tag,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    /// Build a minimal valid classic-xref PDF with `num_pages` empty Letter pages.
    fn build_synthetic_pdf(num_pages: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

        // Object 1: Catalog, Object 2: Pages, Objects 3..3+num_pages: Page objects
        let total_objs = 2 + num_pages;
        let mut offsets = vec![0usize; total_objs + 1];

        offsets[1] = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        let kids: String = (0..num_pages)
            .map(|i| format!("{} 0 R", 3 + i))
            .collect::<Vec<_>>()
            .join(" ");
        offsets[2] = out.len();
        out.extend_from_slice(
            format!(
                "2 0 obj\n<< /Type /Pages /Kids [ {kids} ] /Count {num_pages} >>\nendobj\n"
            )
            .as_bytes(),
        );

        for i in 0..num_pages {
            let obj_num = 3 + i;
            offsets[obj_num] = out.len();
            out.extend_from_slice(
                format!(
                    "{obj_num} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n"
                )
                .as_bytes(),
            );
        }

        let xref_offset = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", total_objs + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for offset in &offsets[1..] {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                total_objs + 1
            )
            .as_bytes(),
        );
        out
    }

    /// Build a minimal valid PDF 1.5 using a FlateDecode Object Stream (`/ObjStm`)
    /// and a FlateDecode Cross-Reference Stream (`/XRef`).
    fn build_xref_stream_pdf() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");

        // Put objects 1 (Catalog), 2 (Pages), 3 (Page 0) inside Object Stream 4 0 obj
        let obj1 = b"<< /Type /Catalog /Pages 2 0 R >>";
        let obj2 = b"<< /Type /Pages /Kids [ 3 0 R ] /Count 1 >>";
        let obj3 = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>";

        let off1 = 0usize;
        let off2 = obj1.len() + 1;
        let off3 = off2 + obj2.len() + 1;
        let header = format!("1 {off1} 2 {off2} 3 {off3}\n");
        let first = header.len();

        let mut raw_objstm = Vec::new();
        raw_objstm.extend_from_slice(header.as_bytes());
        raw_objstm.extend_from_slice(obj1);
        raw_objstm.push(b'\n');
        raw_objstm.extend_from_slice(obj2);
        raw_objstm.push(b'\n');
        raw_objstm.extend_from_slice(obj3);

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw_objstm).unwrap();
        let compressed_objstm = enc.finish().unwrap();

        let obj4_offset = out.len();
        out.extend_from_slice(
            format!(
                "4 0 obj\n<< /Type /ObjStm /N 3 /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
                compressed_objstm.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&compressed_objstm);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        // Object 5: Cross-reference stream covering objects 0..6
        let xref_offset = out.len();
        let mut xref_raw = Vec::new();
        // obj 0: free
        xref_raw.push(0);
        xref_raw.extend_from_slice(&0u32.to_be_bytes());
        xref_raw.extend_from_slice(&65535u16.to_be_bytes());
        // obj 1..3: compressed inside obj 4 at index 0, 1, 2
        for idx in 0u16..3 {
            xref_raw.push(2);
            xref_raw.extend_from_slice(&4u32.to_be_bytes());
            xref_raw.extend_from_slice(&idx.to_be_bytes());
        }
        // obj 4: uncompressed at obj4_offset
        xref_raw.push(1);
        xref_raw.extend_from_slice(&(obj4_offset as u32).to_be_bytes());
        xref_raw.extend_from_slice(&0u16.to_be_bytes());
        // obj 5: uncompressed at xref_offset
        xref_raw.push(1);
        xref_raw.extend_from_slice(&(xref_offset as u32).to_be_bytes());
        xref_raw.extend_from_slice(&0u16.to_be_bytes());

        let mut xref_enc = ZlibEncoder::new(Vec::new(), Compression::default());
        xref_enc.write_all(&xref_raw).unwrap();
        let xref_compressed = xref_enc.finish().unwrap();

        out.extend_from_slice(
            format!(
                "5 0 obj\n<< /Type /XRef /Size 6 /Root 1 0 R /W [1 4 2] /Filter /FlateDecode /Length {} >>\nstream\n",
                xref_compressed.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&xref_compressed);
        out.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
        );
        out
    }

    fn sample_annotations(second_page: usize) -> Vec<PdfAnnotation> {
        vec![
            PdfAnnotation {
                id: "HL000001".to_owned(),
                annotation_type: "highlight".to_owned(),
                text: None,
                comment: "Key finding on page 1".to_owned(),
                color: "#ffd400".to_owned(),
                page_label: None,
                sort_index: None,
                position: AnnotationPosition {
                    page_index: 0,
                    rects: Some(vec![
                        [72.0, 680.5, 420.25, 694.0],
                        [72.0, 664.0, 310.75, 677.5],
                    ]),
                    paths: None,
                    width: None,
                    rotation: None,
                    font_size: None,
                },
                author_name: "Alice Researcher".to_owned(),
                date_modified: "2026-11-27T12:34:56Z".to_owned(),
                tags: vec!["methods".to_owned(), "important".to_owned()],
                transferable: None,
            },
            PdfAnnotation {
                id: "NOTE0001".to_owned(),
                annotation_type: "note".to_owned(),
                text: None,
                comment: "Unicode note: 日本語 café naïve — ∑ ≠ 🎉".to_owned(),
                color: "#2ea8e5".to_owned(),
                page_label: None,
                sort_index: None,
                position: AnnotationPosition {
                    page_index: 0,
                    rects: Some(vec![[120.0, 500.0, 142.0, 522.0]]),
                    paths: None,
                    width: None,
                    rotation: None,
                    font_size: None,
                },
                author_name: "Dr. Müller".to_owned(),
                date_modified: "2026-11-27T13:00:00Z".to_owned(),
                tags: vec![],
                transferable: None,
            },
            PdfAnnotation {
                id: "UL000001".to_owned(),
                annotation_type: "underline".to_owned(),
                text: None,
                comment: "Check citation (Smith & Jones, 2024)".to_owned(),
                color: "#5fb236".to_owned(),
                page_label: None,
                sort_index: None,
                position: AnnotationPosition {
                    page_index: second_page,
                    rects: Some(vec![[90.5, 410.25, 295.0, 423.75]]),
                    paths: None,
                    width: None,
                    rotation: None,
                    font_size: None,
                },
                author_name: "Bob".to_owned(),
                date_modified: "2026-11-27T14:15:00Z".to_owned(),
                tags: vec![],
                transferable: None,
            },
            PdfAnnotation {
                id: "AREA0001".to_owned(),
                annotation_type: "image".to_owned(),
                text: None,
                comment: "Figure 2 ROC curve".to_owned(),
                color: "#a28ae5".to_owned(),
                page_label: None,
                sort_index: None,
                position: AnnotationPosition {
                    page_index: second_page,
                    rects: Some(vec![[100.0, 200.0, 450.5, 390.25]]),
                    paths: None,
                    width: None,
                    rotation: None,
                    font_size: None,
                },
                author_name: "Alice Researcher".to_owned(),
                date_modified: "2026-11-27T14:20:00Z".to_owned(),
                tags: vec!["figure".to_owned()],
                transferable: None,
            },
            PdfAnnotation {
                id: "INK00001".to_owned(),
                annotation_type: "ink".to_owned(),
                text: None,
                comment: "Hand-drawn circle".to_owned(),
                color: "#ff6666".to_owned(),
                page_label: None,
                sort_index: None,
                position: AnnotationPosition {
                    page_index: 0,
                    rects: None,
                    paths: Some(vec![vec![100.0, 100.0, 120.5, 115.25, 140.0, 100.0]]),
                    width: Some(2.5),
                    rotation: None,
                    font_size: None,
                },
                author_name: "Alice Researcher".to_owned(),
                date_modified: "2026-11-27T14:25:00Z".to_owned(),
                tags: vec![],
                transferable: None,
            },
        ]
    }

    fn assert_annotations_roundtrip(expected: &[PdfAnnotation], actual: &[PdfAnnotation]) {
        assert_eq!(
            actual.len(),
            expected.len(),
            "annotation count mismatch: got {actual:?}"
        );
        for exp in expected {
            let found = actual
                .iter()
                .find(|a| a.id == exp.id)
                .unwrap_or_else(|| panic!("missing annotation id {} in {actual:?}", exp.id));
            assert_eq!(found.annotation_type, exp.annotation_type);
            assert_eq!(found.position.page_index, exp.position.page_index);
            assert_eq!(found.position.rects, exp.position.rects);
            assert_eq!(found.position.paths, exp.position.paths);
            assert_eq!(found.position.width, exp.position.width);
            assert_eq!(found.color, exp.color);
            assert_eq!(found.comment, exp.comment);
            assert_eq!(found.author_name, exp.author_name);
            assert_eq!(found.date_modified, exp.date_modified);
            assert_eq!(found.tags, exp.tags);
        }
    }

    #[test]
    fn roundtrip_synthetic_pdf_all_types() {
        let base_pdf = build_synthetic_pdf(2);
        let initial = read_pdf_annotations_result(&base_pdf).unwrap();
        assert_eq!(initial.page_count, 2);
        assert!(initial.annotations.is_empty());
        assert!(!initial.has_any_annotations);

        let input = sample_annotations(1);
        let updated_pdf = write_pdf_annotations(&base_pdf, &input).unwrap();

        // Incremental update must preserve 100% of the original PDF bytes
        assert!(updated_pdf.len() > base_pdf.len());
        assert_eq!(&updated_pdf[..base_pdf.len()], base_pdf.as_slice());

        let result = read_pdf_annotations_result(&updated_pdf).unwrap();
        assert_eq!(result.page_count, 2);
        assert!(result.has_any_annotations);
        assert_annotations_roundtrip(&input, &result.annotations);
    }

    #[test]
    fn roundtrip_xref_stream_and_objstm_pdf() {
        let base_pdf = build_xref_stream_pdf();
        let initial = read_pdf_annotations_result(&base_pdf).unwrap();
        assert_eq!(initial.page_count, 1);
        assert!(initial.annotations.is_empty());

        let input = sample_annotations(0);
        let updated_pdf = write_pdf_annotations(&base_pdf, &input).unwrap();
        assert_eq!(&updated_pdf[..base_pdf.len()], base_pdf.as_slice());

        let read_back = read_pdf_annotations(&updated_pdf).unwrap();
        assert_annotations_roundtrip(&input, &read_back);
    }

    #[test]
    fn chained_incremental_updates_and_idempotent_update() {
        let base_pdf = build_synthetic_pdf(1);
        let first = vec![PdfAnnotation {
            id: "A1".to_owned(),
            annotation_type: "highlight".to_owned(),
            text: None,
            comment: "First version".to_owned(),
            color: "#ffd400".to_owned(),
            page_label: None,
            sort_index: None,
            position: AnnotationPosition {
                page_index: 0,
                rects: Some(vec![[50.0, 700.0, 200.0, 715.0]]),
                paths: None,
                width: None,
                rotation: None,
                font_size: None,
            },
            author_name: "Author".to_owned(),
            date_modified: "2026-11-27T10:00:00Z".to_owned(),
            tags: vec![],
            transferable: None,
        }];
        let pdf1 = write_pdf_annotations(&base_pdf, &first).unwrap();

        let second = vec![
            PdfAnnotation {
                comment: "Updated comment (αβγ)".to_owned(),
                color: "#5fb236".to_owned(),
                ..first[0].clone()
            },
            PdfAnnotation {
                id: "A2".to_owned(),
                annotation_type: "note".to_owned(),
                text: None,
                comment: "Second annotation".to_owned(),
                color: "#2ea8e5".to_owned(),
                page_label: None,
                sort_index: None,
                position: AnnotationPosition {
                    page_index: 0,
                    rects: Some(vec![[300.0, 500.0, 322.0, 522.0]]),
                    paths: None,
                    width: None,
                    rotation: None,
                    font_size: None,
                },
                author_name: "Author".to_owned(),
                date_modified: "2026-11-27T11:00:00Z".to_owned(),
                tags: vec![],
                transferable: None,
            },
        ];
        let pdf2 = write_pdf_annotations(&pdf1, &second).unwrap();
        assert_eq!(&pdf2[..pdf1.len()], pdf1.as_slice());

        let read_back = read_pdf_annotations(&pdf2).unwrap();
        assert_annotations_roundtrip(&second, &read_back);
    }

    #[test]
    fn json_entrypoints_accept_zotero_and_reader_schemas() {
        let base_pdf = build_synthetic_pdf(1);
        let zotero_api_json = r##"[
            {
                "key": "ZOTKEY01",
                "annotationType": "highlight",
                "annotationComment": "From Zotero schema — résumé",
                "annotationColor": "#ffd400",
                "annotationPosition": "{\"pageIndex\":0,\"rects\":[[10,20,100,35]]}",
                "annotationAuthorName": "Ada Lovelace",
                "dateModified": "2026-11-27T09:00:00Z",
                "tags": [{"tag": "classic"}]
            },
            {
                "id": "READER02",
                "type": "area",
                "comment": "Area alias maps to Square/image",
                "color": "#a28ae5",
                "position": {"pageIndex": 0, "rects": [[40, 50, 140, 150]]},
                "authorName": "Grace Hopper",
                "dateModified": "2026-11-27T09:05:00Z"
            }
        ]"##;

        let updated = write_pdf_annotations_json(&base_pdf, zotero_api_json).unwrap();
        let out_json = read_pdf_annotations_json(&updated).unwrap();
        let parsed: ImportAnnotationsResult = serde_json::from_str(&out_json).unwrap();

        assert_eq!(parsed.page_count, 1);
        assert!(parsed.has_any_annotations);
        assert_eq!(parsed.annotations.len(), 2);

        let a1 = parsed.annotations.iter().find(|a| a.id == "ZOTKEY01").unwrap();
        assert_eq!(a1.annotation_type, "highlight");
        assert_eq!(a1.comment, "From Zotero schema — résumé");
        assert_eq!(a1.color, "#ffd400");
        assert_eq!(a1.author_name, "Ada Lovelace");
        assert_eq!(a1.position.rects, Some(vec![[10.0, 20.0, 100.0, 35.0]]));
        assert_eq!(a1.tags, vec!["classic".to_owned()]);

        let a2 = parsed.annotations.iter().find(|a| a.id == "READER02").unwrap();
        assert_eq!(a2.annotation_type, "image");
        assert_eq!(a2.comment, "Area alias maps to Square/image");
    }

    #[test]
    fn encrypted_and_malformed_pdfs_return_unsupported() {
        let malformed = b"not a pdf at all";
        assert!(matches!(
            read_pdf_annotations(malformed),
            Err(CoreError::Unsupported(_))
        ));
        assert!(matches!(
            write_pdf_annotations(malformed, &[]),
            Err(CoreError::Unsupported(_))
        ));

        let mut encrypted = Vec::new();
        encrypted.extend_from_slice(b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n");
        let xref_off = encrypted.len();
        encrypted.extend_from_slice(
            format!(
                "xref\n0 2\n0000000000 65535 f \n0000000009 00000 n \ntrailer\n<< /Size 2 /Root 1 0 R /Encrypt 99 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );
        match read_pdf_annotations(&encrypted) {
            Err(CoreError::Unsupported(msg)) => {
                assert!(msg.contains("encrypted"), "unexpected error: {msg}");
            }
            other => panic!("expected Unsupported(encrypted), got {other:?}"),
        }
        match write_pdf_annotations(&encrypted, &sample_annotations(0)) {
            Err(CoreError::Unsupported(msg)) => {
                assert!(msg.contains("encrypted"), "unexpected error: {msg}");
            }
            other => panic!("expected Unsupported(encrypted), got {other:?}"),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn roundtrip_real_demo_article_pdf() {
        let pdf_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../gpui-rs/assets/demo-article.pdf");
        let orig = std::fs::read(&pdf_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", pdf_path.display()));

        let initial = read_pdf_annotations_result(&orig).unwrap();
        assert!(initial.page_count >= 2, "expected multi-page demo-article.pdf");
        assert!(initial.annotations.is_empty());

        let input = sample_annotations(1);
        let updated = write_pdf_annotations(&orig, &input).unwrap();

        // Incremental update preserves every original byte verbatim
        assert_eq!(&updated[..orig.len()], orig.as_slice());

        let result = read_pdf_annotations_result(&updated).unwrap();
        assert_eq!(result.page_count, initial.page_count);
        assert!(result.has_any_annotations);
        assert_annotations_roundtrip(&input, &result.annotations);

        // Verify original /Link annotations on page 0 were preserved alongside new ones
        let mut doc = read::PdfDocument::parse(&updated).unwrap();
        let pages = doc.collect_pages().unwrap();
        let annots_obj = pages[0].dict_get("Annots").cloned().unwrap();
        let annots_arr = doc.deref(&annots_obj).unwrap();
        let count = match annots_arr {
            read::PdfObject::Array(items) => items.len(),
            _ => panic!("expected /Annots array"),
        };
        // demo-article.pdf page 0 has 17 existing /Link annotations + 3 new page-0 annotations
        assert!(count >= 20, "expected original /Link annots + new annots, got {count}");
    }
}
