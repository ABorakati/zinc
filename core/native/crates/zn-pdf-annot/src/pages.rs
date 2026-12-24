//! Structural PDF page operations and searchable OCR text layer embedding.
//!
//! - Object-pruning `extract_pages`, `split_pdf`, `merge_pdfs`, `delete_pages`
//!   (inherits `/MediaBox`, `/CropBox`, `/Rotate`, and `/Resources`, drops
//!   `/Parent` / `/StructParents` / dangling cross-page `/Dest` links, and
//!   renumbers reachable objects compactly `1..=N`).
//! - Signature-preserving incremental `rotate_pages`, `crop_pages`, and
//!   `embed_ocr_text_layers` (wrapping existing page `/Contents` in `q ... Q`).

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use zn_base::error::{CoreError, CoreResult};

use crate::crypt::StreamKind;
use crate::filters::decode_stream_dict;
use crate::read::{PdfDocument, PdfObject, dict_get, dict_remove, dict_set, normalize_rect};
use crate::write::{
    append_classic_xref_update, append_xref_stream_update, rect_to_pdf_array,
    write_indirect_object, write_pdf_object,
};

/// One glyphless Type 3 font chunk (`<01>..<FE>`) for an embedded OCR text layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrFontSpec {
    /// Resource name without leading slash, e.g. `"ZnOcr0"`.
    pub resource_name: String,
    /// Number of sequential codes `1..=glyph_count` mapped to empty `0 0 d0` charprocs.
    pub glyph_count: u16,
    /// `/ToUnicode` CMap stream bytes.
    pub to_unicode_cmap: Vec<u8>,
}

/// Searchable OCR text layer payload for one 0-based PDF page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrPageLayerSpec {
    pub page_index: usize,
    pub fonts: Vec<OcrFontSpec>,
    /// Invisible `q ... BT 3 Tr /ZnOcr0 ... ET Q` content stream bytes, positioned on the page as
    /// displayed: origin at the bottom left of the visible box, after `/Rotate`.
    pub content_stream: Vec<u8>,
}

/// The `cm` operands that take displayed-page coordinates to the page's own space, for the
/// visible box `view` shown turned `rotate` degrees clockwise.
fn display_to_page_matrix(view: [f64; 4], rotate: i64) -> [f64; 6] {
    let [x0, y0, x1, y1] = view;
    match rotate.rem_euclid(360) {
        90 => [0.0, 1.0, -1.0, 0.0, x1, y0],
        180 => [-1.0, 0.0, 0.0, -1.0, x1, y1],
        270 => [0.0, -1.0, 1.0, 0.0, x0, y1],
        _ => [1.0, 0.0, 0.0, 1.0, x0, y0],
    }
}

/// First line of every OCR content stream, so that a later run can take it out again.
const OCR_LAYER_MARKER: &[u8] = b"%ZincOCR\n";

fn is_ocr_layer(data: &[u8]) -> bool {
    data.starts_with(OCR_LAYER_MARKER)
        // layers written before the marker
        || (data.starts_with(b"q\nBT\n3 Tr\n")
            && data.ends_with(b"ET\nQ\n")
            && data.windows(6).any(|w| w == b"/ZnOcr"))
}

/// The decoded bytes of one `/Contents` entry, if it is a readable stream.
fn content_bytes(doc: &mut PdfDocument<'_>, item: &PdfObject) -> Option<Vec<u8>> {
    match doc.deref(item) {
        Ok(PdfObject::Stream { dict, data }) => decode_stream_dict(&dict, &data).ok(),
        _ => None,
    }
}

/// The entries of a page's `/Contents`, whether it is one stream or an array of them.
fn page_contents(doc: &mut PdfDocument<'_>, contents: Option<PdfObject>) -> Vec<PdfObject> {
    match contents {
        None | Some(PdfObject::Null) => Vec::new(),
        Some(existing @ PdfObject::Ref(..)) => match doc.deref(&existing) {
            Ok(PdfObject::Array(items)) => items,
            _ => vec![existing],
        },
        Some(PdfObject::Array(items)) => items,
        Some(other) => vec![other],
    }
}

/// `pdf_bytes` without the text layers Zinc put on its pages, as an incremental update, or `None`
/// when it has none.
pub fn without_ocr_layers(pdf_bytes: &[u8], password: Option<&str>) -> CoreResult<Option<Vec<u8>>> {
    let mut doc = PdfDocument::parse_with_password(pdf_bytes, password)?;
    // A layer names its fonts `/ZnOcr…` in an uncompressed stream, so only encryption hides one.
    if doc.security.is_none() && !pdf_bytes.windows(6).any(|w| w == b"/ZnOcr") {
        return Ok(None);
    }
    let pages = doc.collect_pages()?;
    let mut out = pdf_bytes.to_vec();
    if !matches!(out.last(), Some(b'\n' | b'\r')) {
        out.push(b'\n');
    }
    let next_obj_num = doc.max_object_num().saturating_add(1).max(1);
    let mut updated_objs = Vec::new();
    for page in &pages {
        let mut contents = page_contents(&mut doc, page.dict_get("Contents").cloned());
        let before = contents.len();
        remove_ocr_layers(&mut doc, &mut contents);
        if contents.len() == before || page.obj_num == 0 {
            continue;
        }
        let mut dict = page.dict.clone();
        dict_set(&mut dict, "Contents".to_owned(), PdfObject::Array(contents));
        let mut page_obj = PdfObject::Dict(dict);
        if let Some(security) = &doc.security {
            security.encrypt_object_strings(page.obj_num, page.gen_num, &mut page_obj);
        }
        let offset = out.len();
        write_indirect_object(&mut out, page.obj_num, page.gen_num, &page_obj);
        updated_objs.push((page.obj_num, page.gen_num, offset));
    }
    if updated_objs.is_empty() {
        return Ok(None);
    }
    if doc.is_xref_stream {
        append_xref_stream_update(&mut out, &doc, next_obj_num, updated_objs)?;
    } else {
        append_classic_xref_update(&mut out, &doc, next_obj_num, updated_objs)?;
    }
    Ok(Some(out))
}

/// Takes earlier OCR layers out of a page's content streams, with the `q` / `Q` pair that was
/// put around the rest for each, so that a new layer replaces them instead of adding to them.
fn remove_ocr_layers(doc: &mut PdfDocument<'_>, contents: &mut Vec<PdfObject>) {
    while contents
        .last()
        .is_some_and(|item| content_bytes(doc, item).is_some_and(|data| is_ocr_layer(&data)))
    {
        contents.pop();
        if let [first, .., last] = contents.as_slice()
            && content_bytes(doc, first).as_deref() == Some(b"q\n".as_slice())
            && content_bytes(doc, last).as_deref() == Some(b"\nQ\n".as_slice())
        {
            contents.pop();
            contents.remove(0);
        }
    }
    // one that another program has since added streams after
    contents.retain(|item| !content_bytes(doc, item).is_some_and(|data| is_ocr_layer(&data)));
}

/// Extract 0-based `page_indices` into a compact standalone PDF, pruning unreachable
/// objects (unreferenced pages, fonts, images, XObjects) while inheriting `/Resources`,
/// `/MediaBox`, `/CropBox`, and `/Rotate` from ancestor `/Pages` nodes.
pub fn extract_pages(
    pdf_bytes: &[u8],
    page_indices: &[usize],
    password: Option<&str>,
) -> CoreResult<Vec<u8>> {
    if page_indices.is_empty() {
        return Err(CoreError::InvalidInput(
            "extract_pages requires at least one page index".to_owned(),
        ));
    }
    let mut doc = PdfDocument::parse_with_password(pdf_bytes, password)?;
    let pages = doc.collect_pages_with_inheritance()?;
    if pages.is_empty() {
        return Err(CoreError::Unsupported("PDF contains no pages".to_owned()));
    }
    for &idx in page_indices {
        if idx >= pages.len() {
            return Err(CoreError::InvalidInput(format!(
                "page index {idx} out of bounds (PDF has {} pages)",
                pages.len()
            )));
        }
    }

    let mut builder = PdfBuilder::new();
    builder.import_pages_from_doc(&mut doc, &pages, page_indices)?;
    Ok(builder.finish())
}

/// Compact unreferenced dead objects from an unsigned, unencrypted PDF while preserving
/// every page in original order.
pub(crate) fn compact_unsigned_pdf(pdf_bytes: &[u8]) -> CoreResult<Vec<u8>> {
    let mut doc = PdfDocument::parse_with_password(pdf_bytes, None)?;
    let pages = doc.collect_pages_with_inheritance()?;
    if pages.is_empty() {
        return Ok(pdf_bytes.to_vec());
    }
    let indices: Vec<usize> = (0..pages.len()).collect();
    let mut builder = PdfBuilder::new();
    builder.import_pages_from_doc(&mut doc, &pages, &indices)?;
    Ok(builder.finish())
}

/// Split a PDF into multiple compact object-pruned PDFs, one per 0-based index list in `groups`.
pub fn split_pdf(
    pdf_bytes: &[u8],
    groups: &[Vec<usize>],
    password: Option<&str>,
) -> CoreResult<Vec<Vec<u8>>> {
    let mut doc = PdfDocument::parse_with_password(pdf_bytes, password)?;
    let pages = doc.collect_pages_with_inheritance()?;
    if pages.is_empty() {
        return Err(CoreError::Unsupported("PDF contains no pages".to_owned()));
    }

    let mut outputs = Vec::with_capacity(groups.len());
    for group in groups {
        if group.is_empty() {
            return Err(CoreError::InvalidInput(
                "split_pdf group cannot be empty".to_owned(),
            ));
        }
        for &idx in group {
            if idx >= pages.len() {
                return Err(CoreError::InvalidInput(format!(
                    "page index {idx} out of bounds (PDF has {} pages)",
                    pages.len()
                )));
            }
        }
        let mut builder = PdfBuilder::new();
        builder.import_pages_from_doc(&mut doc, &pages, group)?;
        outputs.push(builder.finish());
    }
    Ok(outputs)
}

/// Merge two or more PDFs `(bytes, optional_password)` into a single clean PDF with
/// renumbered objects and a unified `/Pages` tree.
pub fn merge_pdfs(inputs: &[(&[u8], Option<&str>)]) -> CoreResult<Vec<u8>> {
    if inputs.is_empty() {
        return Err(CoreError::InvalidInput(
            "merge_pdfs requires at least one input PDF".to_owned(),
        ));
    }

    let mut builder = PdfBuilder::new();
    for &(bytes, password) in inputs {
        let mut doc = PdfDocument::parse_with_password(bytes, password)?;
        let pages = doc.collect_pages_with_inheritance()?;
        if pages.is_empty() {
            return Err(CoreError::Unsupported(
                "input PDF contains no pages".to_owned(),
            ));
        }
        let indices: Vec<usize> = (0..pages.len()).collect();
        builder.import_pages_from_doc(&mut doc, &pages, &indices)?;
    }
    Ok(builder.finish())
}

/// Rotate 0-based `page_indices` by `delta_degrees` (multiple of 90, e.g. `90`, `-90`, `180`).
/// Preserves digital signatures via incremental update.
pub fn rotate_pages(
    pdf_bytes: &[u8],
    page_indices: &[usize],
    delta_degrees: i32,
    password: Option<&str>,
) -> CoreResult<Vec<u8>> {
    if delta_degrees % 90 != 0 {
        return Err(CoreError::InvalidInput(format!(
            "rotation delta {delta_degrees} must be a multiple of 90 degrees"
        )));
    }
    if page_indices.is_empty() {
        return Ok(pdf_bytes.to_vec());
    }

    let mut doc = PdfDocument::parse_with_password(pdf_bytes, password)?;
    let pages = doc.collect_pages()?;
    let inherited = doc.collect_pages_with_inheritance()?;
    if pages.is_empty() {
        return Err(CoreError::Unsupported("PDF contains no pages".to_owned()));
    }

    let mut target_set = HashSet::new();
    for &idx in page_indices {
        if idx >= pages.len() {
            return Err(CoreError::InvalidInput(format!(
                "page index {idx} out of bounds (PDF has {} pages)",
                pages.len()
            )));
        }
        target_set.insert(idx);
    }

    let mut out = pdf_bytes.to_vec();
    if !matches!(out.last(), Some(b'\n' | b'\r')) {
        out.push(b'\n');
    }
    let next_obj_num = doc.max_object_num().saturating_add(1).max(1);
    let mut updated_objs = Vec::new();

    for idx in 0..pages.len() {
        if !target_set.contains(&idx) {
            continue;
        }
        let page = &pages[idx];
        if page.obj_num == 0 {
            return Err(CoreError::Unsupported(format!(
                "page {idx} is not an indirect object"
            )));
        }
        let current_rot = inherited[idx].rotate.unwrap_or(0) as i32;
        let new_rot = (current_rot + delta_degrees).rem_euclid(360);
        let mut dict = page.dict.clone();
        dict_set(&mut dict, "Rotate".to_owned(), PdfObject::Int(new_rot as i64));

        let mut page_obj = PdfObject::Dict(dict);
        if let Some(ref sec) = doc.security {
            sec.encrypt_object_strings(page.obj_num, page.gen_num, &mut page_obj);
        }
        let offset = out.len();
        write_indirect_object(&mut out, page.obj_num, page.gen_num, &page_obj);
        updated_objs.push((page.obj_num, page.gen_num, offset));
    }

    if doc.is_xref_stream {
        append_xref_stream_update(&mut out, &doc, next_obj_num, updated_objs)?;
    } else {
        append_classic_xref_update(&mut out, &doc, next_obj_num, updated_objs)?;
    }
    Ok(out)
}

/// Delete 0-based `page_indices` from a PDF (`CoreError::InvalidInput` if deleting all pages).
pub fn delete_pages(
    pdf_bytes: &[u8],
    page_indices: &[usize],
    password: Option<&str>,
) -> CoreResult<Vec<u8>> {
    let mut doc = PdfDocument::parse_with_password(pdf_bytes, password)?;
    let pages = doc.collect_pages_with_inheritance()?;
    if pages.is_empty() {
        return Err(CoreError::Unsupported("PDF contains no pages".to_owned()));
    }

    let mut delete_set = HashSet::new();
    for &idx in page_indices {
        if idx >= pages.len() {
            return Err(CoreError::InvalidInput(format!(
                "page index {idx} out of bounds (PDF has {} pages)",
                pages.len()
            )));
        }
        delete_set.insert(idx);
    }

    let keep: Vec<usize> = (0..pages.len()).filter(|i| !delete_set.contains(i)).collect();
    if keep.is_empty() {
        return Err(CoreError::InvalidInput(
            "cannot delete all pages from PDF".to_owned(),
        ));
    }

    let mut builder = PdfBuilder::new();
    builder.import_pages_from_doc(&mut doc, &pages, &keep)?;
    Ok(builder.finish())
}

/// Set `/CropBox` `[x0, y0, x1, y1]` (in PDF user-space points) on 0-based `page_indices`.
pub fn crop_pages(
    pdf_bytes: &[u8],
    page_indices: &[usize],
    crop_box: [f64; 4],
    password: Option<&str>,
) -> CoreResult<Vec<u8>> {
    if !crop_box.iter().all(|v| v.is_finite()) {
        return Err(CoreError::InvalidInput(
            "crop_box coordinates must be finite numbers".to_owned(),
        ));
    }
    let norm = normalize_rect(crop_box);
    if norm[2] <= norm[0] || norm[3] <= norm[1] {
        return Err(CoreError::InvalidInput(
            "crop_box must have positive width and height".to_owned(),
        ));
    }
    if page_indices.is_empty() {
        return Ok(pdf_bytes.to_vec());
    }

    let mut doc = PdfDocument::parse_with_password(pdf_bytes, password)?;
    let pages = doc.collect_pages()?;
    if pages.is_empty() {
        return Err(CoreError::Unsupported("PDF contains no pages".to_owned()));
    }

    let mut target_set = HashSet::new();
    for &idx in page_indices {
        if idx >= pages.len() {
            return Err(CoreError::InvalidInput(format!(
                "page index {idx} out of bounds (PDF has {} pages)",
                pages.len()
            )));
        }
        target_set.insert(idx);
    }

    let mut out = pdf_bytes.to_vec();
    if !matches!(out.last(), Some(b'\n' | b'\r')) {
        out.push(b'\n');
    }
    let next_obj_num = doc.max_object_num().saturating_add(1).max(1);
    let mut updated_objs = Vec::new();

    for idx in 0..pages.len() {
        if !target_set.contains(&idx) {
            continue;
        }
        let page = &pages[idx];
        if page.obj_num == 0 {
            return Err(CoreError::Unsupported(format!(
                "page {idx} is not an indirect object"
            )));
        }
        let mut dict = page.dict.clone();
        dict_set(&mut dict, "CropBox".to_owned(), rect_to_pdf_array(norm));

        let mut page_obj = PdfObject::Dict(dict);
        if let Some(ref sec) = doc.security {
            sec.encrypt_object_strings(page.obj_num, page.gen_num, &mut page_obj);
        }
        let offset = out.len();
        write_indirect_object(&mut out, page.obj_num, page.gen_num, &page_obj);
        updated_objs.push((page.obj_num, page.gen_num, offset));
    }

    if doc.is_xref_stream {
        append_xref_stream_update(&mut out, &doc, next_obj_num, updated_objs)?;
    } else {
        append_classic_xref_update(&mut out, &doc, next_obj_num, updated_objs)?;
    }
    Ok(out)
}

/// Attach searchable invisible Type 3 OCR text layers to one or more pages via incremental
/// update (wrapping existing page `/Contents` in `q ... Q` so graphics state never leaks
/// into the OCR stream!). A layer an earlier call put on the page is replaced. A font
/// resource the page already has is never overwritten: the new font takes another name.
pub fn embed_ocr_text_layers(
    pdf_bytes: &[u8],
    layers: &[OcrPageLayerSpec],
    password: Option<&str>,
) -> CoreResult<Vec<u8>> {
    if layers.is_empty() {
        return Ok(pdf_bytes.to_vec());
    }

    let mut doc = PdfDocument::parse_with_password(pdf_bytes, password)?;
    let pages = doc.collect_pages()?;
    let inherited = doc.collect_pages_with_inheritance()?;
    if pages.is_empty() {
        return Err(CoreError::Unsupported(
            "PDF contains no pages for OCR layer embedding".to_owned(),
        ));
    }
    for layer in layers {
        if layer.page_index >= pages.len() {
            return Err(CoreError::InvalidInput(format!(
                "OCR layer page_index {} out of bounds (PDF has {} pages)",
                layer.page_index,
                pages.len()
            )));
        }
    }

    let mut out = pdf_bytes.to_vec();
    if !matches!(out.last(), Some(b'\n' | b'\r')) {
        out.push(b'\n');
    }

    let mut next_obj_num = doc.max_object_num().saturating_add(1).max(1);
    let mut updated_objs: Vec<(u32, u16, usize)> = Vec::new();

    let emit_obj = |out: &mut Vec<u8>,
                    next_obj_num: &mut u32,
                    updated_objs: &mut Vec<(u32, u16, usize)>,
                    mut obj: PdfObject,
                    sec: &Option<crate::crypt::SecurityHandler>|
     -> u32 {
        let num = *next_obj_num;
        *next_obj_num = next_obj_num.saturating_add(1);
        if let Some(s) = sec {
            s.encrypt_object_strings(num, 0, &mut obj);
            if let PdfObject::Stream {
                ref mut dict,
                ref mut data,
            } = obj
            {
                *data = s.encrypt_stream(num, 0, data, StreamKind::Normal);
                dict_set(dict, "Length".to_owned(), PdfObject::Int(data.len() as i64));
            }
        }
        let off = out.len();
        write_indirect_object(out, num, 0, &obj);
        updated_objs.push((num, 0, off));
        num
    };

    // Single shared empty glyphless charproc (`0 0 d0\n`) for all OCR Type 3 fonts.
    let charproc_data = b"0 0 d0\n".to_vec();
    let charproc_obj = PdfObject::Stream {
        dict: vec![("Length".to_owned(), PdfObject::Int(charproc_data.len() as i64))],
        data: charproc_data,
    };
    let charproc_num = emit_obj(&mut out, &mut next_obj_num, &mut updated_objs, charproc_obj, &doc.security);

    let sec = doc.security.clone();

    for layer in layers {
        let page = &pages[layer.page_index];
        if page.obj_num == 0 {
            return Err(CoreError::Unsupported(format!(
                "page {} is not an indirect object",
                layer.page_index
            )));
        }

        // Clone page /Resources (including inherited resources) so shared dicts aren't mutated.
        let mut resources_dict: Vec<(String, PdfObject)> = match inherited[layer.page_index]
            .resources
            .clone()
        {
            Some(res_ref) => doc
                .deref(&res_ref)?
                .as_dict()
                .map(<[_]>::to_vec)
                .unwrap_or_default(),
            None => Vec::new(),
        };

        let mut font_dict: Vec<(String, PdfObject)> = match dict_get(&resources_dict, "Font").cloned() {
            Some(font_ref) => doc
                .deref(&font_ref)?
                .as_dict()
                .map(<[_]>::to_vec)
                .unwrap_or_default(),
            None => Vec::new(),
        };

        let mut contents = page_contents(&mut doc, page.dict_get("Contents").cloned());
        remove_ocr_layers(&mut doc, &mut contents);

        let mut content_stream = layer.content_stream.clone();
        for font_spec in &layer.fonts {
            let mut name = font_spec.resource_name.clone();
            let mut suffix = 0u32;
            while dict_get(&font_dict, &name).is_some() {
                suffix += 1;
                name = format!("{}_{suffix}", font_spec.resource_name);
            }
            if suffix > 0 {
                // the stream is operators and hex strings, all ASCII
                content_stream = String::from_utf8_lossy(&content_stream)
                    .replace(&format!("/{} ", font_spec.resource_name), &format!("/{name} "))
                    .into_bytes();
            }

            let cmap_data = font_spec.to_unicode_cmap.clone();
            let cmap_obj = PdfObject::Stream {
                dict: vec![("Length".to_owned(), PdfObject::Int(cmap_data.len() as i64))],
                data: cmap_data,
            };
            let cmap_num = emit_obj(&mut out, &mut next_obj_num, &mut updated_objs, cmap_obj, &sec);

            let glyph_count = usize::from(font_spec.glyph_count);
            let mut diffs = Vec::with_capacity(glyph_count + 1);
            diffs.push(PdfObject::Int(1));
            for _ in 0..glyph_count {
                diffs.push(PdfObject::Name("g".to_owned()));
            }
            let widths: Vec<PdfObject> = (0..glyph_count).map(|_| PdfObject::Int(500)).collect();
            let last_char = font_spec.glyph_count as i64;

            let type3_dict = vec![
                ("Type".to_owned(), PdfObject::Name("Font".to_owned())),
                ("Subtype".to_owned(), PdfObject::Name("Type3".to_owned())),
                (
                    "FontBBox".to_owned(),
                    PdfObject::Array(vec![
                        PdfObject::Int(0),
                        PdfObject::Int(0),
                        PdfObject::Int(1000),
                        PdfObject::Int(1000),
                    ]),
                ),
                (
                    "FontMatrix".to_owned(),
                    PdfObject::Array(vec![
                        PdfObject::Real(0.001),
                        PdfObject::Int(0),
                        PdfObject::Int(0),
                        PdfObject::Real(0.001),
                        PdfObject::Int(0),
                        PdfObject::Int(0),
                    ]),
                ),
                (
                    "CharProcs".to_owned(),
                    PdfObject::Dict(vec![("g".to_owned(), PdfObject::Ref(charproc_num, 0))]),
                ),
                (
                    "Encoding".to_owned(),
                    PdfObject::Dict(vec![
                        ("Type".to_owned(), PdfObject::Name("Encoding".to_owned())),
                        ("Differences".to_owned(), PdfObject::Array(diffs)),
                    ]),
                ),
                ("FirstChar".to_owned(), PdfObject::Int(1)),
                ("LastChar".to_owned(), PdfObject::Int(last_char.max(1))),
                ("Widths".to_owned(), PdfObject::Array(widths)),
                ("Resources".to_owned(), PdfObject::Dict(Vec::new())),
                ("ToUnicode".to_owned(), PdfObject::Ref(cmap_num, 0)),
            ];
            let font_num = emit_obj(
                &mut out,
                &mut next_obj_num,
                &mut updated_objs,
                PdfObject::Dict(type3_dict),
                &sec,
            );
            dict_set(&mut font_dict, name, PdfObject::Ref(font_num, 0));
        }

        dict_set(&mut resources_dict, "Font".to_owned(), PdfObject::Dict(font_dict));

        // Emit OCR content stream, moved from the displayed page into page space.
        let rotate = inherited[layer.page_index].rotate.unwrap_or(0);
        let [a, b, c, d, e, f] = display_to_page_matrix(page.view, rotate);
        let mut ocr_data = OCR_LAYER_MARKER.to_vec();
        ocr_data.extend_from_slice(format!("q {a} {b} {c} {d} {e} {f} cm\n").as_bytes());
        ocr_data.extend_from_slice(&content_stream);
        ocr_data.extend_from_slice(b"\nQ\n");
        let ocr_obj = PdfObject::Stream {
            dict: vec![("Length".to_owned(), PdfObject::Int(ocr_data.len() as i64))],
            data: ocr_data,
        };
        let ocr_num = emit_obj(&mut out, &mut next_obj_num, &mut updated_objs, ocr_obj, &sec);

        // Wrap existing /Contents in `q ... Q` so graphics state never leaks into OCR text.
        let new_contents = if contents.is_empty() {
            PdfObject::Ref(ocr_num, 0)
        } else {
            let q_obj = PdfObject::Stream {
                dict: vec![("Length".to_owned(), PdfObject::Int(2))],
                data: b"q\n".to_vec(),
            };
            let end_q_obj = PdfObject::Stream {
                dict: vec![("Length".to_owned(), PdfObject::Int(3))],
                data: b"\nQ\n".to_vec(),
            };
            let q_num = emit_obj(&mut out, &mut next_obj_num, &mut updated_objs, q_obj, &sec);
            let end_q_num =
                emit_obj(&mut out, &mut next_obj_num, &mut updated_objs, end_q_obj, &sec);

            contents.insert(0, PdfObject::Ref(q_num, 0));
            contents.push(PdfObject::Ref(end_q_num, 0));
            contents.push(PdfObject::Ref(ocr_num, 0));
            PdfObject::Array(contents)
        };

        let mut updated_page_dict = page.dict.clone();
        dict_set(
            &mut updated_page_dict,
            "Resources".to_owned(),
            PdfObject::Dict(resources_dict),
        );
        dict_set(&mut updated_page_dict, "Contents".to_owned(), new_contents);

        let mut page_obj = PdfObject::Dict(updated_page_dict);
        if let Some(ref s) = sec {
            s.encrypt_object_strings(page.obj_num, page.gen_num, &mut page_obj);
        }
        let page_off = out.len();
        write_indirect_object(&mut out, page.obj_num, page.gen_num, &page_obj);
        updated_objs.push((page.obj_num, page.gen_num, page_off));
    }

    if doc.is_xref_stream {
        append_xref_stream_update(&mut out, &doc, next_obj_num, updated_objs)?;
    } else {
        append_classic_xref_update(&mut out, &doc, next_obj_num, updated_objs)?;
    }

    Ok(out)
}

/// Compact object-pruning PDF builder (`1 = Catalog`, `2 = Pages`, `3..=N = imported objects`).
struct PdfBuilder {
    objects: Vec<(u32, PdfObject)>,
    kids: Vec<PdfObject>,
    next_id: u32,
}

impl PdfBuilder {
    fn new() -> Self {
        Self {
            objects: Vec::new(),
            kids: Vec::new(),
            next_id: 3, // 1 = Catalog, 2 = Pages
        }
    }

    fn alloc(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn import_pages_from_doc(
        &mut self,
        doc: &mut PdfDocument<'_>,
        all_pages: &[crate::read::InheritedPageInfo],
        selected_indices: &[usize],
    ) -> CoreResult<()> {
        // Identify all indirect object numbers that are `/Page` nodes so dangling
        // cross-page `/Dest` / `/A` links cannot pull unextracted pages into BFS.
        let raw_pages = doc.collect_pages().unwrap_or_default();
        let mut all_page_ids = HashSet::new();
        for p in &raw_pages {
            if p.obj_num != 0 {
                all_page_ids.insert(p.obj_num);
            }
        }

        let mut remap: HashMap<u32, u32> = HashMap::new();
        let mut queue: VecDeque<u32> = VecDeque::new();
        let mut imported_page_ids = Vec::with_capacity(selected_indices.len());

        // Pre-allocate new object numbers for each selected page first so `/P` self-refs
        // inside kept annotations resolve cleanly to the extracted page objects.
        let mut selected_page_new_ids = HashMap::new();
        for &idx in selected_indices {
            let new_page_id = self.alloc();
            imported_page_ids.push(new_page_id);
            if let Some(rp) = raw_pages.get(idx) {
                if rp.obj_num != 0 {
                    selected_page_new_ids.insert(rp.obj_num, new_page_id);
                    remap.entry(rp.obj_num).or_insert(new_page_id);
                }
            }
        }

        let mut page_dicts_to_finalize: Vec<(u32, Vec<(String, PdfObject)>)> =
            Vec::with_capacity(selected_indices.len());

        for (slot, &idx) in selected_indices.iter().enumerate() {
            let info = &all_pages[idx];
            let new_page_id = imported_page_ids[slot];
            let mut page_dict = info.dict.clone();

            // Materialize inherited geometry and resources onto the standalone page dict.
            dict_set(&mut page_dict, "Type".to_owned(), PdfObject::Name("Page".to_owned()));
            dict_set(&mut page_dict, "Parent".to_owned(), PdfObject::Ref(2, 0));
            dict_set(
                &mut page_dict,
                "MediaBox".to_owned(),
                rect_to_pdf_array(info.media_box),
            );
            if let Some(crop) = info.crop_box {
                dict_set(&mut page_dict, "CropBox".to_owned(), rect_to_pdf_array(crop));
            }
            if let Some(rot) = info.rotate {
                dict_set(&mut page_dict, "Rotate".to_owned(), PdfObject::Int(rot));
            }
            if let Some(res) = &info.resources {
                dict_set(&mut page_dict, "Resources".to_owned(), res.clone());
            }

            // Drop stale tree/bead/structure back-references.
            dict_remove(&mut page_dict, "StructParents");
            dict_remove(&mut page_dict, "B");
            dict_remove(&mut page_dict, "Tabs");

            // Rewrite all indirect refs inside the page dict, enqueueing reachable deps.
            let mut rewritten = PdfObject::Dict(page_dict);
            rewrite_refs(
                &mut rewritten,
                &mut remap,
                &mut queue,
                &mut self.next_id,
                &all_page_ids,
                &selected_page_new_ids,
            );
            if let PdfObject::Dict(d) = rewritten {
                page_dicts_to_finalize.push((new_page_id, d));
            }
            self.kids.push(PdfObject::Ref(new_page_id, 0));
        }

        // BFS over all reachable indirect objects referenced by the selected pages.
        let mut visited: HashSet<u32> = HashSet::new();
        while let Some(orig_num) = queue.pop_front() {
            if !visited.insert(orig_num) {
                continue;
            }
            let Some(&new_num) = remap.get(&orig_num) else {
                continue;
            };
            if selected_page_new_ids.contains_key(&orig_num) {
                continue; // Already materialized above.
            }
            let mut obj = doc.resolve_object(orig_num)?;
            // Skip stray /Page, /Pages, or /Catalog objects that slipped past filtering.
            if let Some(d) = obj.as_dict() {
                if matches!(
                    dict_get(d, "Type").and_then(PdfObject::as_name),
                    Some("Page" | "Pages" | "Catalog")
                ) {
                    self.objects.push((new_num, PdfObject::Null));
                    continue;
                }
            }
            if let PdfObject::Stream {
                ref mut dict,
                ref data,
            } = obj
            {
                // Ensure /Length is a direct integer matching the exact serialized byte count
                // before scanning refs so stale indirect /Length objects are pruned.
                dict_set(dict, "Length".to_owned(), PdfObject::Int(data.len() as i64));
            }
            rewrite_refs(
                &mut obj,
                &mut remap,
                &mut queue,
                &mut self.next_id,
                &all_page_ids,
                &selected_page_new_ids,
            );
            self.objects.push((new_num, obj));
        }

        for (page_id, page_dict) in page_dicts_to_finalize {
            self.objects.push((page_id, PdfObject::Dict(page_dict)));
        }

        Ok(())
    }

    fn finish(mut self) -> Vec<u8> {
        let count = self.kids.len() as i64;
        self.objects.push((
            1,
            PdfObject::Dict(vec![
                ("Type".to_owned(), PdfObject::Name("Catalog".to_owned())),
                ("Pages".to_owned(), PdfObject::Ref(2, 0)),
            ]),
        ));
        self.objects.push((
            2,
            PdfObject::Dict(vec![
                ("Type".to_owned(), PdfObject::Name("Pages".to_owned())),
                ("Kids".to_owned(), PdfObject::Array(self.kids)),
                ("Count".to_owned(), PdfObject::Int(count)),
            ]),
        ));
        self.objects.sort_by_key(|(num, _)| *num);

        let total_objs = self.next_id as usize;
        let mut offsets = vec![0usize; total_objs];

        let mut out = Vec::with_capacity(self.objects.len() * 128 + 256);
        out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

        for (num, obj) in &self.objects {
            if (*num as usize) < offsets.len() {
                offsets[*num as usize] = out.len();
            }
            write_indirect_object(&mut out, *num, 0, obj);
        }

        let xref_offset = out.len();
        out.extend_from_slice(format!("xref\n0 {total_objs}\n").as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for &off in &offsets[1..] {
            if off == 0 {
                out.extend_from_slice(b"0000000000 65535 f \n");
            } else {
                out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
        }
        let trailer = PdfObject::Dict(vec![
            ("Size".to_owned(), PdfObject::Int(total_objs as i64)),
            ("Root".to_owned(), PdfObject::Ref(1, 0)),
        ]);
        out.extend_from_slice(b"trailer\n");
        write_pdf_object(&mut out, &trailer);
        out.extend_from_slice(format!("\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes());
        out
    }
}

fn rewrite_refs(
    obj: &mut PdfObject,
    remap: &mut HashMap<u32, u32>,
    queue: &mut VecDeque<u32>,
    next_id: &mut u32,
    all_page_ids: &HashSet<u32>,
    selected_page_new_ids: &HashMap<u32, u32>,
) {
    match obj {
        PdfObject::Ref(orig_num, gen_num) => {
            if let Some(&new_page_id) = selected_page_new_ids.get(orig_num) {
                *orig_num = new_page_id;
                *gen_num = 0;
                return;
            }
            // Drop dangling cross-page references pointing to non-extracted pages.
            if all_page_ids.contains(orig_num) {
                *obj = PdfObject::Null;
                return;
            }
            let new_num = if let Some(&existing) = remap.get(orig_num) {
                existing
            } else {
                let id = *next_id;
                *next_id = next_id.saturating_add(1);
                remap.insert(*orig_num, id);
                queue.push_back(*orig_num);
                id
            };
            *orig_num = new_num;
            *gen_num = 0;
        }
        PdfObject::Array(items) => {
            for item in items {
                rewrite_refs(item, remap, queue, next_id, all_page_ids, selected_page_new_ids);
            }
        }
        PdfObject::Dict(entries) | PdfObject::Stream { dict: entries, .. } => {
            let is_link = dict_get(entries, "Subtype").and_then(PdfObject::as_name) == Some("Link");
            let is_page = dict_get(entries, "Type").and_then(PdfObject::as_name) == Some("Page");
            for (k, v) in entries.iter_mut() {
                // Keep /Parent pointing to the new unified Pages tree (2 0 R).
                if is_page && k == "Parent" {
                    continue;
                }
                if is_link && (k == "Dest" || k == "A") {
                    if contains_non_selected_page_ref(v, all_page_ids, selected_page_new_ids) {
                        *v = PdfObject::Null;
                        continue;
                    }
                }
                rewrite_refs(v, remap, queue, next_id, all_page_ids, selected_page_new_ids);
            }
        }
        _ => {}
    }
}

fn contains_non_selected_page_ref(
    obj: &PdfObject,
    all_page_ids: &HashSet<u32>,
    selected_page_new_ids: &HashMap<u32, u32>,
) -> bool {
    match obj {
        PdfObject::Ref(n, _) => {
            all_page_ids.contains(n) && !selected_page_new_ids.contains_key(n)
        }
        PdfObject::Array(items) => items
            .iter()
            .any(|i| contains_non_selected_page_ref(i, all_page_ids, selected_page_new_ids)),
        PdfObject::Dict(entries) => entries
            .iter()
            .any(|(_, v)| contains_non_selected_page_ref(v, all_page_ids, selected_page_new_ids)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_ocr_run_replaces_the_first_layer_and_leaves_its_font_alone() {
        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
            "4 0 obj\n<< /Length 7 >>\nstream\n0 0 m S\nendstream\nendobj\n",
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut xref = String::from("xref\n0 5\n0000000000 65535 f \n");
        for object in objects {
            xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.extend_from_slice(object.as_bytes());
        }
        let start = pdf.len();
        pdf.extend_from_slice(xref.as_bytes());
        pdf.extend_from_slice(
            format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n").as_bytes(),
        );
        let run = |input: &[u8], text: &str| {
            let layer = OcrPageLayerSpec {
                page_index: 0,
                fonts: vec![OcrFontSpec {
                    resource_name: "ZnOcr0".to_owned(),
                    glyph_count: 1,
                    to_unicode_cmap: text.as_bytes().to_vec(),
                }],
                content_stream: format!("q\nBT\n3 Tr\n/ZnOcr0 12 Tf <01> Tj % {text}\nET\nQ\n")
                    .into_bytes(),
            };
            embed_ocr_text_layers(input, &[layer], None).unwrap()
        };
        let twice = run(&run(&pdf, "first"), "second");

        let mut doc = PdfDocument::parse(&twice).unwrap();
        let page = doc.collect_pages().unwrap().remove(0);
        let Some(PdfObject::Array(items)) = page.dict_get("Contents").cloned() else {
            panic!("contents should be an array");
        };
        let streams: Vec<String> = items
            .iter()
            .map(|item| String::from_utf8(content_bytes(&mut doc, item).unwrap()).unwrap())
            .collect();
        // one `q`, the page's own drawing, one `Q`, one layer
        assert_eq!(streams.len(), 4, "{streams:?}");
        assert_eq!(streams[1], "0 0 m S");
        assert!(streams[3].contains("% second") && !streams[3].contains("% first"));
        assert!(streams[3].contains("/ZnOcr0_1 12 Tf"), "{}", streams[3]);

        let resources = doc.deref(page.dict_get("Resources").unwrap()).unwrap();
        let fonts = doc.deref(dict_get(resources.as_dict().unwrap(), "Font").unwrap()).unwrap();
        for (name, text) in [("ZnOcr0", "first"), ("ZnOcr0_1", "second")] {
            let font = doc.deref(dict_get(fonts.as_dict().unwrap(), name).unwrap()).unwrap();
            let cmap = dict_get(font.as_dict().unwrap(), "ToUnicode").unwrap().clone();
            assert_eq!(content_bytes(&mut doc, &cmap).unwrap(), text.as_bytes(), "{name}");
        }
        // layers written without the marker line are recognised too
        assert!(is_ocr_layer(b"q\nBT\n3 Tr\n/ZnOcr0 12 Tf <01> Tj\nET\nQ\n"));
    }

    #[test]
    fn ocr_layer_is_placed_on_the_displayed_part_of_a_rotated_cropped_page() {
        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /Rotate 90 >>\nendobj\n",
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /CropBox [10 20 510 720] >>\nendobj\n",
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut xref = String::from("xref\n0 4\n0000000000 65535 f \n");
        for object in objects {
            xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.extend_from_slice(object.as_bytes());
        }
        let start = pdf.len();
        pdf.extend_from_slice(xref.as_bytes());
        pdf.extend_from_slice(
            format!("trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n").as_bytes(),
        );

        let layer = OcrPageLayerSpec {
            page_index: 0,
            fonts: Vec::new(),
            content_stream: b"BT ET".to_vec(),
        };
        let updated = embed_ocr_text_layers(&pdf, &[layer], None).unwrap();
        // displayed bottom left = page point (510, 20); displayed "right" runs up the page
        assert!(String::from_utf8_lossy(&updated).contains("q 0 1 -1 0 510 20 cm\nBT ET\nQ\n"));
    }
}
