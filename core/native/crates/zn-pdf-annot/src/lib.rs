#![forbid(unsafe_code)]

//! Pure-Rust PDF annotation reader, writer, security handler, stream filter
//! decoder, appearance generator, atomic saveback, and structural page toolkit
//! for Zinc.
//!
//! Reads and writes Zotero/Zinc-compatible PDF annotations (`/Highlight`,
//! `/Underline`, `/Squiggly`, `/StrikeOut`, `/Text`, `/Square`, `/Circle`,
//! `/FreeText`, `/Ink`, `/Line`, `/Polygon`, `/PolyLine`, `/Stamp`, `/Caret`)
//! without external C/JS runtimes, suitable for both native N-API and
//! `wasm32-unknown-unknown` builds.

pub mod appearance;
pub mod atomic;
pub mod crypt;
pub mod filters;
pub mod pages;
pub mod read;
pub mod write;

/// Starts the id [`read_pdf_annotations`] makes up for an annotation the file gives none.
pub const DERIVED_ID_PREFIX: &str = "zn-pdf-";

pub use atomic::{
    atomic_write_verified_pdf, reserve_new_file, verify_pdf_bytes, write_new_verified_pdf,
};
pub use pages::{
    OcrFontSpec, OcrPageLayerSpec, crop_pages, delete_pages, embed_ocr_text_layers, extract_pages,
    merge_pdfs, rotate_pages, split_pdf, without_ocr_layers,
};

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

/// Password-aware annotation import (supports unencrypted AND Standard Security Handler R2–R6 PDFs).
pub fn read_pdf_annotations_with_password(
    pdf_bytes: &[u8],
    password: Option<&str>,
) -> CoreResult<ImportAnnotationsResult> {
    read::read_annotations_result_with_password(pdf_bytes, password)
}

/// Options controlling annotation writeback, deletion sync, `/AP` generation, and dead-byte compaction.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WriteAnnotationsOptions {
    /// Optional user or owner password for R2–R6 encrypted PDFs.
    pub password: Option<String>,
    /// Explicit annotation IDs (`NM` / Zinc keys) to remove from `/Annots` arrays.
    pub deleted_ids: Vec<String>,
    /// Generate standard `/AP << /N ... >>` Form XObject appearance streams so external viewers
    /// (Preview, Acrobat, Chrome, Edge) render every annotation identically (default `true`).
    pub generate_appearances: bool,
    /// Compact unreferenced dead objects when the PDF has NO digital signatures (`/FT /Sig` / `/DocMDP`).
    /// Signed PDFs ALWAYS force byte-preserving incremental append regardless of this flag!
    pub compact_if_unsigned: bool,
}

impl Default for WriteAnnotationsOptions {
    fn default() -> Self {
        Self {
            password: None,
            deleted_ids: Vec::new(),
            generate_appearances: true,
            compact_if_unsigned: false,
        }
    }
}

/// Sync annotations (insert, update, and remove `deleted_ids` from `/Annots`), generating `/AP /N`
/// appearance streams, preserving `R2–R6` encryption on new/modified objects, and auto-forcing
/// incremental update whenever a digital signature (`/FT /Sig` or `/DocMDP`) is present.
pub fn sync_pdf_annotations(
    pdf_bytes: &[u8],
    annotations: &[PdfAnnotation],
    opts: &WriteAnnotationsOptions,
) -> CoreResult<Vec<u8>> {
    write::sync_annotations(pdf_bytes, annotations, opts)
}

/// Check whether a PDF contains any digital signature field (`/FT /Sig` or `/Perms /DocMDP`).
pub fn has_digital_signature(pdf_bytes: &[u8]) -> bool {
    read::has_digital_signature(pdf_bytes, None)
}

/// Why a text layer must not be written into a PDF file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextLayerRefusal {
    /// The file is digitally signed, or has a box waiting for a signature.
    Signed,
    /// The file is encrypted and does not allow changes, or cannot be opened for writing.
    Protected,
}

/// Why the pages of `pdf_bytes` must be left as they are, `None` when a text layer may be added.
pub fn text_layer_refusal(pdf_bytes: &[u8], password: Option<&str>) -> Option<TextLayerRefusal> {
    // A signature's `/ByteRange` is always written out plainly, so this finds it in a file whose
    // objects cannot be read.
    if pdf_bytes.windows(10).any(|w| w == b"/ByteRange")
        || read::has_digital_signature(pdf_bytes, password)
    {
        return Some(TextLayerRefusal::Signed);
    }
    let Ok(doc) = read::PdfDocument::parse_with_password(pdf_bytes, password) else {
        return Some(TextLayerRefusal::Protected);
    };
    // Bit 4 of `/P` is permission to change the contents; the owner password overrides it.
    let forbidden = doc.security.as_ref().is_some_and(|security| {
        security.auth() != crypt::AuthRole::Owner && security.dict().p & 0x8 == 0
    });
    forbidden.then_some(TextLayerRefusal::Protected)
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
    fn annotation_without_an_id_gets_a_stable_one_that_the_writer_matches() {
        let mut unnamed = sample_annotations(0).swap_remove(0);
        unnamed.id = String::new();
        let base_pdf = write_pdf_annotations(&build_synthetic_pdf(1), &[unnamed]).unwrap();

        let id = read_pdf_annotations(&base_pdf).unwrap()[0].id.clone();
        assert!(id.starts_with(DERIVED_ID_PREFIX), "{id}");
        assert_eq!(read_pdf_annotations(&base_pdf).unwrap()[0].id, id);

        let opts = WriteAnnotationsOptions {
            deleted_ids: vec![id],
            ..Default::default()
        };
        let removed = sync_pdf_annotations(&base_pdf, &[], &opts).unwrap();
        assert!(read_pdf_annotations(&removed).unwrap().is_empty());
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

    /// Build a synthetic encrypted PDF using the given `CryptAlgorithm`.
    fn build_encrypted_pdf(
        alg: crypt::CryptAlgorithm,
        user_pw: &str,
        owner_pw: &str,
    ) -> Vec<u8> {
        let id0 = *b"ZINC0123456789AB";
        let seed = [0x5Au8; 32];
        let sec = crypt::SecurityHandler::create(alg, user_pw, owner_pw, -4, true, &id0, seed);

        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = vec![0usize; 5];

        offsets[1] = out.len();
        write::write_indirect_object(
            &mut out,
            1,
            0,
            &read::PdfObject::Dict(vec![
                ("Type".to_owned(), read::PdfObject::Name("Catalog".to_owned())),
                ("Pages".to_owned(), read::PdfObject::Ref(2, 0)),
            ]),
        );
        offsets[2] = out.len();
        write::write_indirect_object(
            &mut out,
            2,
            0,
            &read::PdfObject::Dict(vec![
                ("Type".to_owned(), read::PdfObject::Name("Pages".to_owned())),
                (
                    "Kids".to_owned(),
                    read::PdfObject::Array(vec![read::PdfObject::Ref(3, 0)]),
                ),
                ("Count".to_owned(), read::PdfObject::Int(1)),
            ]),
        );
        offsets[3] = out.len();
        write::write_indirect_object(
            &mut out,
            3,
            0,
            &read::PdfObject::Dict(vec![
                ("Type".to_owned(), read::PdfObject::Name("Page".to_owned())),
                ("Parent".to_owned(), read::PdfObject::Ref(2, 0)),
                (
                    "MediaBox".to_owned(),
                    read::PdfObject::Array(vec![
                        read::PdfObject::Int(0),
                        read::PdfObject::Int(0),
                        read::PdfObject::Int(612),
                        read::PdfObject::Int(792),
                    ]),
                ),
            ]),
        );
        offsets[4] = out.len();
        write::write_indirect_object(
            &mut out,
            4,
            0,
            &read::PdfObject::Dict(sec.dict().to_pdf_dict()),
        );

        let xref_offset = out.len();
        out.extend_from_slice(b"xref\n0 5\n0000000000 65535 f \n");
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        let trailer = read::PdfObject::Dict(vec![
            ("Size".to_owned(), read::PdfObject::Int(5)),
            ("Root".to_owned(), read::PdfObject::Ref(1, 0)),
            ("Encrypt".to_owned(), read::PdfObject::Ref(4, 0)),
            (
                "ID".to_owned(),
                read::PdfObject::Array(vec![
                    read::PdfObject::Str(id0.to_vec()),
                    read::PdfObject::Str(id0.to_vec()),
                ]),
            ),
        ]);
        out.extend_from_slice(b"trailer\n");
        write::write_pdf_object(&mut out, &trailer);
        out.extend_from_slice(format!("\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes());
        out
    }

    #[test]
    fn encrypted_r4_aes128_and_r6_aes256_roundtrip_and_empty_password() {
        for alg in [crypt::CryptAlgorithm::Aes128, crypt::CryptAlgorithm::Aes256] {
            // 1. Non-empty user password
            let enc_pdf = build_encrypted_pdf(alg, "secret-user", "secret-owner");
            assert!(matches!(
                read_pdf_annotations_with_password(&enc_pdf, None),
                Err(CoreError::InvalidInput(_))
            ));
            assert!(matches!(
                read_pdf_annotations_with_password(&enc_pdf, Some("wrong")),
                Err(CoreError::InvalidInput(_))
            ));

            let ann = vec![PdfAnnotation {
                id: "ENC001".to_owned(),
                annotation_type: "highlight".to_owned(),
                text: None,
                comment: "Encrypted highlight café".to_owned(),
                color: "#ffd400".to_owned(),
                page_label: None,
                sort_index: None,
                position: AnnotationPosition {
                    page_index: 0,
                    rects: Some(vec![[72.0, 700.0, 300.0, 714.0]]),
                    paths: None,
                    width: None,
                    rotation: None,
                    font_size: None,
                },
                author_name: "Alice".to_owned(),
                date_modified: "2026-12-19T00:00:00Z".to_owned(),
                tags: vec!["encrypted".to_owned()],
                transferable: None,
            }];

            let opts = WriteAnnotationsOptions {
                password: Some("secret-user".to_owned()),
                ..WriteAnnotationsOptions::default()
            };
            let updated = sync_pdf_annotations(&enc_pdf, &ann, &opts).unwrap();
            assert_eq!(&updated[..enc_pdf.len()], enc_pdf.as_slice());

            let imported =
                read_pdf_annotations_with_password(&updated, Some("secret-user")).unwrap();
            assert_eq!(imported.annotations.len(), 1);
            assert_eq!(imported.annotations[0].id, "ENC001");
            assert_eq!(imported.annotations[0].comment, "Encrypted highlight café");
            assert_eq!(imported.annotations[0].tags, vec!["encrypted".to_owned()]);

            // 2. Empty user password auto-tried when password is None
            let empty_pw_pdf = build_encrypted_pdf(alg, "", "owner-only");
            let updated_empty = sync_pdf_annotations(
                &empty_pw_pdf,
                &ann,
                &WriteAnnotationsOptions::default(),
            )
            .unwrap();
            let imported_empty = read_pdf_annotations_with_password(&updated_empty, None).unwrap();
            assert_eq!(imported_empty.annotations.len(), 1);
            assert_eq!(imported_empty.annotations[0].id, "ENC001");
        }
    }

    #[test]
    fn appearance_streams_and_catmull_rom_ink_and_extended_subtypes() {
        let base_pdf = build_synthetic_pdf(1);
        let mk_rect_ann = |id: &str, kind: &str, comment: &str| PdfAnnotation {
            id: id.to_owned(),
            annotation_type: kind.to_owned(),
            text: None,
            comment: comment.to_owned(),
            color: "#ffd400".to_owned(),
            page_label: None,
            sort_index: None,
            position: AnnotationPosition {
                page_index: 0,
                rects: Some(vec![[50.0, 600.0, 200.0, 620.0]]),
                paths: None,
                width: Some(2.0),
                rotation: None,
                font_size: Some(12.0),
            },
            author_name: "Alice".to_owned(),
            date_modified: "2026-12-19T10:00:00Z".to_owned(),
            tags: vec![],
            transferable: None,
        };

        let anns = vec![
            mk_rect_ann("AP_HL", "highlight", "Highlight"),
            mk_rect_ann("AP_SQ", "squiggly", "Squiggly"),
            mk_rect_ann("AP_CI", "circle", "Circle"),
            mk_rect_ann("AP_FT", "freetext", "Hello FreeText Box"),
            PdfAnnotation {
                id: "AP_INK".to_owned(),
                annotation_type: "ink".to_owned(),
                text: None,
                comment: "Smooth curve".to_owned(),
                color: "#ff0000".to_owned(),
                page_label: None,
                sort_index: None,
                position: AnnotationPosition {
                    page_index: 0,
                    rects: None,
                    paths: Some(vec![vec![
                        10.0, 10.0, 30.0, 50.0, 60.0, 40.0, 90.0, 80.0,
                    ]]),
                    width: Some(2.5),
                    rotation: None,
                    font_size: None,
                },
                author_name: "Alice".to_owned(),
                date_modified: "2026-12-19T10:00:00Z".to_owned(),
                tags: vec![],
                transferable: None,
            },
        ];

        let updated =
            sync_pdf_annotations(&base_pdf, &anns, &WriteAnnotationsOptions::default()).unwrap();

        // Read back every subtype including squiggly and circle.
        let imported = read_pdf_annotations(&updated).unwrap();
        assert_eq!(imported.len(), 5);
        for (id, expected_type) in [
            ("AP_HL", "highlight"),
            ("AP_SQ", "squiggly"),
            ("AP_CI", "circle"),
            ("AP_FT", "text"),
            ("AP_INK", "ink"),
        ] {
            let found = imported.iter().find(|a| a.id == id).unwrap();
            assert_eq!(found.annotation_type, expected_type);
        }

        // Verify every annotation has /AP << /N <Form XObject> >> and Ink uses cubic Bézier `c`.
        let mut doc = read::PdfDocument::parse(&updated).unwrap();
        let pages = doc.collect_pages().unwrap();
        let annots_ref = pages[0].dict_get("Annots").cloned().unwrap();
        let annots_arr = doc.deref(&annots_ref).unwrap();
        let items = annots_arr.as_array().unwrap().to_vec();
        assert_eq!(items.len(), 5);

        let mut saw_ink_bezier = false;
        let mut saw_highlight_gs = false;
        let mut saw_freetext_bt = false;

        for item in items {
            let annot = doc.deref(&item).unwrap();
            let dict = annot.as_dict().unwrap().to_vec();
            let subtype = read::dict_get(&dict, "Subtype")
                .and_then(read::PdfObject::as_name)
                .unwrap();
            let ap_obj = read::dict_get(&dict, "AP")
                .cloned()
                .expect("annotation must contain /AP");
            let ap_dict = doc.deref(&ap_obj).unwrap();
            let n_ref = read::dict_get(ap_dict.as_dict().unwrap(), "N")
                .cloned()
                .expect("/AP must contain /N");
            let n_stream = doc.deref(&n_ref).unwrap();
            let (sd, sdata) = match n_stream {
                read::PdfObject::Stream { dict, data } => (dict, data),
                other => panic!("expected Form XObject stream for /{subtype}, got {other:?}"),
            };
            assert_eq!(
                read::dict_get(&sd, "Subtype").and_then(read::PdfObject::as_name),
                Some("Form")
            );
            let text = String::from_utf8_lossy(&sdata);
            match subtype {
                "Ink" => {
                    assert!(text.contains(" c\n") || text.contains(" c "), "expected cubic Bezier `c` in Ink stream: {text}");
                    saw_ink_bezier = true;
                }
                "Highlight" => {
                    assert!(text.contains("/GS0 gs"), "expected /GS0 gs in Highlight stream: {text}");
                    saw_highlight_gs = true;
                }
                "FreeText" => {
                    assert!(text.contains("BT") && text.contains("Tf") && text.contains("Tj"), "expected text operators in FreeText stream: {text}");
                    saw_freetext_bt = true;
                }
                _ => {}
            }
        }
        assert!(saw_ink_bezier && saw_highlight_gs && saw_freetext_bt);
    }

    #[test]
    fn deletion_sync_removes_deleted_ids_from_annots() {
        let base_pdf = build_synthetic_pdf(1);
        let initial = sample_annotations(0);
        let with_annots = write_pdf_annotations(&base_pdf, &initial).unwrap();
        assert_eq!(read_pdf_annotations(&with_annots).unwrap().len(), initial.len());

        let opts = WriteAnnotationsOptions {
            deleted_ids: vec!["HL000001".to_owned(), "Zotero-INK00001".to_owned()],
            ..WriteAnnotationsOptions::default()
        };
        let after_delete = sync_pdf_annotations(&with_annots, &[], &opts).unwrap();
        let remaining = read_pdf_annotations(&after_delete).unwrap();
        assert_eq!(remaining.len(), initial.len() - 2);
        assert!(remaining.iter().all(|a| a.id != "HL000001" && a.id != "INK00001"));
    }

    #[test]
    fn signed_pdf_preserves_prefix_even_with_compact_if_unsigned() {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = vec![0usize; 5];
        offsets[1] = out.len();
        out.extend_from_slice(
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>\nendobj\n",
        );
        offsets[2] = out.len();
        out.extend_from_slice(
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
        );
        offsets[3] = out.len();
        out.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n",
        );
        offsets[4] = out.len();
        out.extend_from_slice(
            b"4 0 obj\n<< /Type /Annot /Subtype /Widget /FT /Sig /T (Sig1) >>\nendobj\n",
        );
        let xref_off = out.len();
        out.extend_from_slice(b"xref\n0 5\n0000000000 65535 f \n");
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n")
                .as_bytes(),
        );

        assert!(has_digital_signature(&out));

        let opts = WriteAnnotationsOptions {
            compact_if_unsigned: true,
            ..WriteAnnotationsOptions::default()
        };
        let ann = vec![sample_annotations(0)[0].clone()];
        let updated = sync_pdf_annotations(&out, &ann, &opts).unwrap();
        assert!(updated.len() > out.len());
        assert_eq!(
            &updated[..out.len()],
            out.as_slice(),
            "signed PDF must keep exact original prefix bytes untouched"
        );
        assert!(!has_digital_signature(&build_synthetic_pdf(1)));
    }

    #[test]
    fn pages_extract_pruning_split_merge_rotate_delete_crop_and_ocr() {
        // Build a 3-page PDF where page 2 references a large 128 KiB dummy stream.
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = vec![0usize; 7];
        offsets[1] = pdf.len();
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        offsets[2] = pdf.len();
        pdf.extend_from_slice(
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>\nendobj\n",
        );
        offsets[3] = pdf.len();
        pdf.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n",
        );
        offsets[4] = pdf.len();
        pdf.extend_from_slice(
            b"4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n",
        );
        offsets[5] = pdf.len();
        pdf.extend_from_slice(
            b"5 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R >>\nendobj\n",
        );
        let big_payload = vec![b'X'; 128 * 1024];
        offsets[6] = pdf.len();
        pdf.extend_from_slice(
            format!("6 0 obj\n<< /Length {} >>\nstream\n", big_payload.len()).as_bytes(),
        );
        pdf.extend_from_slice(&big_payload);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        let xref_off = pdf.len();
        pdf.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n")
                .as_bytes(),
        );

        // extract_pages on page 0 must prune page 2's 128 KiB stream.
        let p0 = extract_pages(&pdf, &[0], None).unwrap();
        assert!(
            p0.len() < 4096,
            "expected pruned 1-page PDF to be tiny, got {} bytes",
            p0.len()
        );
        assert_eq!(read_pdf_annotations_result(&p0).unwrap().page_count, 1);

        // split_pdf
        let parts = split_pdf(&pdf, &[vec![0], vec![1, 2]], None).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(read_pdf_annotations_result(&parts[0]).unwrap().page_count, 1);
        assert_eq!(read_pdf_annotations_result(&parts[1]).unwrap().page_count, 2);

        // merge_pdfs
        let merged = merge_pdfs(&[(&parts[0], None), (&parts[1], None)]).unwrap();
        assert_eq!(read_pdf_annotations_result(&merged).unwrap().page_count, 3);

        // rotate_pages
        let rotated = rotate_pages(&p0, &[0], 90, None).unwrap();
        let mut rdoc = read::PdfDocument::parse(&rotated).unwrap();
        let rpages = rdoc.collect_pages().unwrap();
        assert_eq!(
            rpages[0].dict_get("Rotate").and_then(read::PdfObject::as_i64),
            Some(90)
        );
        assert!(rotate_pages(&p0, &[0], 45, None).is_err());

        // crop_pages
        let cropped = crop_pages(&p0, &[0], [36.0, 36.0, 576.0, 756.0], None).unwrap();
        let mut cdoc = read::PdfDocument::parse(&cropped).unwrap();
        let cpages = cdoc.collect_pages().unwrap();
        assert!(cpages[0].dict_get("CropBox").is_some());

        // delete_pages (refuses deleting all pages)
        let deleted = delete_pages(&pdf, &[2], None).unwrap();
        assert_eq!(read_pdf_annotations_result(&deleted).unwrap().page_count, 2);
        assert!(deleted.len() < 4096);
        assert!(matches!(
            delete_pages(&p0, &[0], None),
            Err(CoreError::InvalidInput(_))
        ));

        // embed_ocr_text_layers
        let layer = OcrPageLayerSpec {
            page_index: 0,
            fonts: vec![OcrFontSpec {
                resource_name: "ZnOcr0".to_owned(),
                glyph_count: 2,
                to_unicode_cmap: b"/CIDInit /ProcSet findresource begin begincmap 1 beginbfchar <01> <0041> endbfchar endcmap end".to_vec(),
            }],
            content_stream: b"q BT 3 Tr /ZnOcr0 12 Tf 72 720 Td <0102> Tj ET Q\n".to_vec(),
        };
        let ocr_pdf = embed_ocr_text_layers(&p0, &[layer], None).unwrap();
        assert_eq!(&ocr_pdf[..p0.len()], p0.as_slice());
        let mut odoc = read::PdfDocument::parse(&ocr_pdf).unwrap();
        let opages = odoc.collect_pages().unwrap();
        let res_obj = opages[0].dict_get("Resources").cloned().unwrap();
        let res = odoc.deref(&res_obj).unwrap();
        let font_obj = read::dict_get(res.as_dict().unwrap(), "Font")
            .cloned()
            .unwrap();
        let font_dict = odoc.deref(&font_obj).unwrap();
        assert!(read::dict_get(font_dict.as_dict().unwrap(), "ZnOcr0").is_some());
        let ocr_str = String::from_utf8_lossy(&ocr_pdf);
        assert!(ocr_str.contains("3 Tr /ZnOcr0"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn atomic_write_verified_pdf_valid_and_rejects_bad() {
        let dir = std::env::temp_dir().join(format!("zn-pdf-annot-atomic-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let target = dir.join("out.pdf");

        assert!(atomic_write_verified_pdf(&target, b"corrupt bytes").is_err());
        assert!(!target.exists());

        let valid = build_synthetic_pdf(1);
        atomic_write_verified_pdf(&target, &valid).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), valid);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
