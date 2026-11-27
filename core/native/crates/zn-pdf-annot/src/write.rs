//! Fast pure-Rust PDF Incremental Update writer for annotations.
//!
//! Appends ONLY the new/updated `/Annot` indirect objects, updated page
//! dictionaries (with updated `/Annots` arrays), and an incremental `xref`
//! section (classic `xref` table + `trailer`, OR PDF 1.5+ `/XRef` stream
//! matching the original PDF's format) with `/Prev` pointing to the original
//! `startxref`. Preserves 100% of original PDF bytes, fonts, images, and
//! structure.

use std::collections::BTreeMap;

use zn_base::error::{CoreError, CoreResult};

use crate::PdfAnnotation;
use crate::read::{PdfDocument, PdfObject, dict_get, dict_set, normalize_rect, round3};

/// Append annotations onto `pdf_bytes` via a PDF incremental update.
pub(crate) fn write_annotations(
    pdf_bytes: &[u8],
    annotations: &[PdfAnnotation],
) -> CoreResult<Vec<u8>> {
    let mut doc = PdfDocument::parse(pdf_bytes)?;
    let pages = doc.collect_pages()?;
    if pages.is_empty() {
        return Err(CoreError::Unsupported(
            "PDF contains no pages to annotate".to_owned(),
        ));
    }

    if annotations.is_empty() {
        return Ok(pdf_bytes.to_vec());
    }

    // Group annotations by page index while validating page bounds upfront.
    let mut by_page: BTreeMap<usize, Vec<&PdfAnnotation>> = BTreeMap::new();
    for ann in annotations {
        if ann.position.page_index >= pages.len() {
            return Err(CoreError::InvalidInput(format!(
                "annotation pageIndex {} out of bounds (PDF has {} pages)",
                ann.position.page_index,
                pages.len()
            )));
        }
        by_page
            .entry(ann.position.page_index)
            .or_default()
            .push(ann);
    }

    // Copy original PDF bytes verbatim; incremental updates append after %%EOF.
    let mut out = Vec::with_capacity(pdf_bytes.len() + annotations.len() * 512 + 512);
    out.extend_from_slice(pdf_bytes);
    if !matches!(out.last(), Some(b'\n' | b'\r')) {
        out.push(b'\n');
    }

    let mut next_obj_num = doc.max_object_num().saturating_add(1).max(1);
    let mut updated_objs: Vec<(u32, u16, usize)> = Vec::new();

    for (page_idx, page_annots) in by_page {
        let page = &pages[page_idx];
        if page.obj_num == 0 {
            return Err(CoreError::Unsupported(format!(
                "page {page_idx} is not an indirect object"
            )));
        }

        // Collect IDs of incoming annotations on this page so re-writing an
        // existing Zotero annotation replaces it instead of duplicating it.
        let incoming_ids: Vec<&str> = page_annots
            .iter()
            .map(|a| a.id.as_str())
            .filter(|id| !id.is_empty())
            .collect();

        // Preserve existing page /Annots (e.g. /Link annotations or prior markups).
        let mut annots_array: Vec<PdfObject> = Vec::new();
        if let Some(existing_field) = page.dict_get("Annots").cloned() {
            let resolved = doc.deref(&existing_field)?;
            if let Some(existing_items) = resolved.as_array().map(<[_]>::to_vec) {
                for item in existing_items {
                    let is_replaced = if !incoming_ids.is_empty() {
                        if let Ok(existing_obj) = doc.deref(&item) {
                            if let Some(existing_dict) = existing_obj.as_dict().map(<[_]>::to_vec) {
                                doc.extract_annotation_id(&existing_dict)
                                    .is_some_and(|id| incoming_ids.contains(&id.as_str()))
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !is_replaced {
                        annots_array.push(item);
                    }
                }
            }
        }

        // Serialize each new annotation as a fresh indirect object.
        for ann in page_annots {
            let annot_dict = build_annotation_dict(ann, page.obj_num, page.gen_num)?;
            let obj_num = next_obj_num;
            next_obj_num = next_obj_num.saturating_add(1);

            let offset = out.len();
            write_indirect_object(&mut out, obj_num, 0, &PdfObject::Dict(annot_dict));
            updated_objs.push((obj_num, 0, offset));
            annots_array.push(PdfObject::Ref(obj_num, 0));
        }

        // Write updated page dictionary with the new /Annots array.
        let mut updated_page_dict = page.dict.clone();
        dict_set(
            &mut updated_page_dict,
            "Annots".to_owned(),
            PdfObject::Array(annots_array),
        );
        let page_offset = out.len();
        write_indirect_object(
            &mut out,
            page.obj_num,
            page.gen_num,
            &PdfObject::Dict(updated_page_dict),
        );
        updated_objs.push((page.obj_num, page.gen_num, page_offset));
    }

    if doc.is_xref_stream {
        append_xref_stream_update(&mut out, &doc, next_obj_num, updated_objs)?;
    } else {
        append_classic_xref_update(&mut out, &doc, next_obj_num, updated_objs)?;
    }

    Ok(out)
}

fn build_annotation_dict(
    ann: &PdfAnnotation,
    page_obj_num: u32,
    page_gen_num: u16,
) -> CoreResult<Vec<(String, PdfObject)>> {
    let kind = ann.annotation_type.to_ascii_lowercase();
    let subtype = match kind.as_str() {
        "highlight" => "Highlight",
        "underline" => "Underline",
        "strikeout" => "StrikeOut",
        "note" => "Text",
        "image" | "area" => "Square",
        "ink" => "Ink",
        "text" | "freetext" => "FreeText",
        other => {
            return Err(CoreError::InvalidInput(format!(
                "unsupported annotation type '{other}'"
            )));
        }
    };

    let mut dict = Vec::with_capacity(16);
    dict.push(("Type".to_owned(), PdfObject::Name("Annot".to_owned())));
    dict.push(("Subtype".to_owned(), PdfObject::Name(subtype.to_owned())));
    dict.push(("P".to_owned(), PdfObject::Ref(page_obj_num, page_gen_num)));
    dict.push(("F".to_owned(), PdfObject::Int(4))); // Print flag

    let rgb = parse_hex_color(&ann.color);

    match subtype {
        "Highlight" | "Underline" | "StrikeOut" => {
            let rects = normalized_rects(&ann.position.rects, subtype)?;
            let bounds = container_rect(&rects);
            dict.push(("Rect".to_owned(), rect_to_pdf_array(bounds)));
            dict.push(("QuadPoints".to_owned(), rects_to_quad_points(&rects)));
        }
        "Text" => {
            let rects = normalized_rects(&ann.position.rects, subtype)?;
            let bounds = container_rect(&rects);
            dict.push(("Rect".to_owned(), rect_to_pdf_array(bounds)));
            dict.push((
                "Border".to_owned(),
                PdfObject::Array(vec![PdfObject::Int(0), PdfObject::Int(0), PdfObject::Int(1)]),
            ));
        }
        "Square" => {
            let rects = normalized_rects(&ann.position.rects, subtype)?;
            let bounds = container_rect(&rects);
            dict.push(("Rect".to_owned(), rect_to_pdf_array(bounds)));
            dict.push((
                "BS".to_owned(),
                PdfObject::Dict(vec![("W".to_owned(), PdfObject::Int(2))]),
            ));
        }
        "FreeText" => {
            let rects = normalized_rects(&ann.position.rects, subtype)?;
            let bounds = container_rect(&rects);
            let rotation = ann.position.rotation.unwrap_or(0).rem_euclid(360);
            let font_size = (ann.position.font_size.unwrap_or(12.0) * 10.0).round() / 10.0;
            let [r, g, b] = rgb.unwrap_or([0.0, 0.0, 0.0]);
            let da = format!(
                "/Helvetica {} Tf {} {} {} rg",
                format_real(font_size),
                format_real(r),
                format_real(g),
                format_real(b),
            );
            dict.push(("Rect".to_owned(), rect_to_pdf_array(bounds)));
            dict.push(("Zotero:Rect".to_owned(), rect_to_pdf_array(bounds)));
            dict.push(("Zotero:Rotation".to_owned(), PdfObject::Int(rotation as i64)));
            dict.push(("Zotero:FontSize".to_owned(), PdfObject::Real(font_size)));
            if let Some(color) = rgb {
                dict.push(("Zotero:Color".to_owned(), rgb_to_pdf_array(color)));
            }
            dict.push(("DA".to_owned(), PdfObject::Str(da.into_bytes())));
            dict.push((
                "Border".to_owned(),
                PdfObject::Array(vec![PdfObject::Int(0), PdfObject::Int(0), PdfObject::Int(1)]),
            ));
        }
        "Ink" => {
            let raw_paths = ann.position.paths.as_deref().ok_or_else(|| {
                CoreError::InvalidInput("ink annotation requires position.paths".to_owned())
            })?;
            if raw_paths.is_empty() {
                return Err(CoreError::InvalidInput(
                    "ink annotation requires at least one path".to_owned(),
                ));
            }
            let width = round3(ann.position.width.unwrap_or(2.0).max(0.1));
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut pdf_paths = Vec::with_capacity(raw_paths.len());

            for path in raw_paths {
                if path.len() < 2 || path.len() % 2 != 0 {
                    return Err(CoreError::InvalidInput(
                        "each ink path must contain an even, non-empty sequence of coordinates"
                            .to_owned(),
                    ));
                }
                let mut pdf_coords = Vec::with_capacity(path.len());
                for pair in path.chunks_exact(2) {
                    let x = round3(pair[0]);
                    let y = round3(pair[1]);
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                    pdf_coords.push(PdfObject::Real(x));
                    pdf_coords.push(PdfObject::Real(y));
                }
                pdf_paths.push(PdfObject::Array(pdf_coords));
            }

            let bounds = [
                round3(min_x - width),
                round3(min_y - width),
                round3(max_x + width),
                round3(max_y + width),
            ];
            dict.push(("Rect".to_owned(), rect_to_pdf_array(bounds)));
            dict.push(("InkList".to_owned(), PdfObject::Array(pdf_paths)));
            dict.push((
                "BS".to_owned(),
                PdfObject::Dict(vec![
                    ("Type".to_owned(), PdfObject::Name("Border".to_owned())),
                    ("S".to_owned(), PdfObject::Name("N".to_owned())),
                    ("W".to_owned(), PdfObject::Real(width)),
                ]),
            ));
        }
        _ => unreachable!(),
    }

    if let Some(color) = rgb {
        dict.push(("C".to_owned(), rgb_to_pdf_array(color)));
    }
    dict.push(("CA".to_owned(), PdfObject::Int(1)));

    if !ann.comment.is_empty() {
        dict.push(("Contents".to_owned(), encode_pdf_text_object(&ann.comment)));
    }
    if !ann.author_name.is_empty() {
        let encoded = encode_pdf_text_object(&ann.author_name);
        dict.push(("T".to_owned(), encoded.clone()));
        dict.push(("Zotero:AuthorName".to_owned(), encoded));
    }
    if !ann.date_modified.is_empty() {
        let pdf_date = iso_to_pdf_date(&ann.date_modified);
        dict.push(("M".to_owned(), PdfObject::Str(pdf_date.into_bytes())));
    }
    if !ann.id.is_empty() {
        let nm = if ann.id.starts_with("Zotero-") {
            ann.id.clone()
        } else {
            format!("Zotero-{}", ann.id)
        };
        let key = ann.id.strip_prefix("Zotero-").unwrap_or(&ann.id);
        dict.push(("NM".to_owned(), encode_pdf_text_object(&nm)));
        dict.push(("Zotero:Key".to_owned(), encode_pdf_text_object(key)));
    }
    if !ann.tags.is_empty() {
        let tags_json = serde_json::to_string(&ann.tags)?;
        dict.push(("Zotero:Tags".to_owned(), encode_pdf_text_object(&tags_json)));
    }

    Ok(dict)
}

fn normalized_rects(rects: &Option<Vec<[f64; 4]>>, subtype: &str) -> CoreResult<Vec<[f64; 4]>> {
    let Some(list) = rects.as_deref() else {
        return Err(CoreError::InvalidInput(format!(
            "/{subtype} annotation requires position.rects"
        )));
    };
    if list.is_empty() {
        return Err(CoreError::InvalidInput(format!(
            "/{subtype} annotation requires at least one rect"
        )));
    }
    Ok(list
        .iter()
        .map(|&r| {
            let nr = normalize_rect(r);
            [round3(nr[0]), round3(nr[1]), round3(nr[2]), round3(nr[3])]
        })
        .collect())
}

fn container_rect(rects: &[[f64; 4]]) -> [f64; 4] {
    let mut bounds = rects[0];
    for r in &rects[1..] {
        bounds[0] = bounds[0].min(r[0]);
        bounds[1] = bounds[1].min(r[1]);
        bounds[2] = bounds[2].max(r[2]);
        bounds[3] = bounds[3].max(r[3]);
    }
    bounds
}

fn rect_to_pdf_array(r: [f64; 4]) -> PdfObject {
    PdfObject::Array(vec![
        PdfObject::Real(r[0]),
        PdfObject::Real(r[1]),
        PdfObject::Real(r[2]),
        PdfObject::Real(r[3]),
    ])
}

fn rects_to_quad_points(rects: &[[f64; 4]]) -> PdfObject {
    let mut quads = Vec::with_capacity(rects.len() * 8);
    for r in rects {
        // Standard Zotero/PDF QuadPoints ordering: TL, TR, BL, BR
        quads.push(PdfObject::Real(r[0]));
        quads.push(PdfObject::Real(r[3]));
        quads.push(PdfObject::Real(r[2]));
        quads.push(PdfObject::Real(r[3]));
        quads.push(PdfObject::Real(r[0]));
        quads.push(PdfObject::Real(r[1]));
        quads.push(PdfObject::Real(r[2]));
        quads.push(PdfObject::Real(r[1]));
    }
    PdfObject::Array(quads)
}

fn rgb_to_pdf_array(rgb: [f64; 3]) -> PdfObject {
    PdfObject::Array(vec![
        PdfObject::Real(rgb[0]),
        PdfObject::Real(rgb[1]),
        PdfObject::Real(rgb[2]),
    ])
}

fn parse_hex_color(hex: &str) -> Option<[f64; 3]> {
    let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    let (r, g, b) = match s.len() {
        6 => (
            u8::from_str_radix(&s[0..2], 16).ok()?,
            u8::from_str_radix(&s[2..4], 16).ok()?,
            u8::from_str_radix(&s[4..6], 16).ok()?,
        ),
        3 => {
            let r = u8::from_str_radix(&s[0..1], 16).ok()?;
            let g = u8::from_str_radix(&s[1..2], 16).ok()?;
            let b = u8::from_str_radix(&s[2..3], 16).ok()?;
            (r * 17, g * 17, b * 17)
        }
        _ => return None,
    };
    Some([r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0])
}

/// Encode text as raw ASCII bytes when printable ASCII, or UTF-16BE with BOM
/// (`0xFE 0xFF`) when non-ASCII (serialized as a `<FEFF...>` hex string).
fn encode_pdf_text_object(s: &str) -> PdfObject {
    if s.bytes()
        .all(|b| (0x20..=0x7E).contains(&b) || matches!(b, b'\n' | b'\r' | b'\t'))
    {
        PdfObject::Str(s.as_bytes().to_vec())
    } else {
        let mut bytes = Vec::with_capacity(2 + s.len() * 2);
        bytes.push(0xFE);
        bytes.push(0xFF);
        for unit in s.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        PdfObject::Str(bytes)
    }
}

/// Convert ISO-8601 date (`YYYY-MM-DDTHH:MM:SSZ`) to PDF date (`D:YYYYMMDDHHmmSSZ00'00'`).
fn iso_to_pdf_date(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.starts_with("D:") {
        return trimmed.to_owned();
    }
    let digits: String = trimmed
        .chars()
        .take(19)
        .filter(char::is_ascii_digit)
        .collect();
    if digits.len() >= 14 {
        format!("D:{}Z00'00'", &digits[..14])
    } else if digits.len() >= 8 {
        format!("D:{:0<14}Z00'00'", digits)
    } else {
        trimmed.to_owned()
    }
}

fn append_classic_xref_update(
    out: &mut Vec<u8>,
    doc: &PdfDocument<'_>,
    next_obj_num: u32,
    mut updated_objs: Vec<(u32, u16, usize)>,
) -> CoreResult<()> {
    updated_objs.sort_by_key(|&(obj_num, _, _)| obj_num);

    let new_xref_offset = out.len();
    out.extend_from_slice(b"xref\n");

    for group in group_consecutive(&updated_objs) {
        let start = group[0].0;
        let count = group.len();
        out.extend_from_slice(format!("{start} {count}\n").as_bytes());
        for &(_, gen_num, offset) in group {
            out.extend_from_slice(format!("{offset:010} {gen_num:05} n \n").as_bytes());
        }
    }

    let mut trailer_dict = Vec::new();
    trailer_dict.push(("Size".to_owned(), PdfObject::Int(next_obj_num as i64)));
    if let Some(root) = dict_get(&doc.trailer, "Root") {
        trailer_dict.push(("Root".to_owned(), root.clone()));
    } else {
        return Err(CoreError::Unsupported(
            "missing /Root in original PDF trailer".to_owned(),
        ));
    }
    if let Some(info) = dict_get(&doc.trailer, "Info") {
        trailer_dict.push(("Info".to_owned(), info.clone()));
    }
    if let Some(id) = dict_get(&doc.trailer, "ID") {
        trailer_dict.push(("ID".to_owned(), id.clone()));
    }
    trailer_dict.push(("Prev".to_owned(), PdfObject::Int(doc.startxref as i64)));

    out.extend_from_slice(b"trailer\n");
    write_pdf_object(out, &PdfObject::Dict(trailer_dict));
    out.extend_from_slice(format!("\nstartxref\n{new_xref_offset}\n%%EOF\n").as_bytes());
    Ok(())
}

fn append_xref_stream_update(
    out: &mut Vec<u8>,
    doc: &PdfDocument<'_>,
    next_obj_num: u32,
    mut updated_objs: Vec<(u32, u16, usize)>,
) -> CoreResult<()> {
    let xref_obj_num = next_obj_num;
    let new_size = next_obj_num.saturating_add(1);
    let new_xref_offset = out.len();

    updated_objs.push((xref_obj_num, 0, new_xref_offset));
    updated_objs.sort_by_key(|&(obj_num, _, _)| obj_num);

    let max_offset = updated_objs
        .iter()
        .map(|&(_, _, off)| off)
        .max()
        .unwrap_or(0);
    let offset_width: usize = if max_offset > u32::MAX as usize { 8 } else { 4 };

    let mut index_arr = Vec::new();
    let mut stream_bytes = Vec::with_capacity(updated_objs.len() * (1 + offset_width + 2));

    for group in group_consecutive(&updated_objs) {
        index_arr.push(PdfObject::Int(group[0].0 as i64));
        index_arr.push(PdfObject::Int(group.len() as i64));
        for &(_, gen_num, offset) in group {
            stream_bytes.push(1u8); // type 1: uncompressed in-use object
            if offset_width == 4 {
                stream_bytes.extend_from_slice(&(offset as u32).to_be_bytes());
            } else {
                stream_bytes.extend_from_slice(&(offset as u64).to_be_bytes());
            }
            stream_bytes.extend_from_slice(&gen_num.to_be_bytes());
        }
    }

    let mut xref_dict = Vec::new();
    xref_dict.push(("Type".to_owned(), PdfObject::Name("XRef".to_owned())));
    xref_dict.push(("Size".to_owned(), PdfObject::Int(new_size as i64)));
    xref_dict.push((
        "W".to_owned(),
        PdfObject::Array(vec![
            PdfObject::Int(1),
            PdfObject::Int(offset_width as i64),
            PdfObject::Int(2),
        ]),
    ));
    xref_dict.push(("Index".to_owned(), PdfObject::Array(index_arr)));
    if let Some(root) = dict_get(&doc.trailer, "Root") {
        xref_dict.push(("Root".to_owned(), root.clone()));
    } else {
        return Err(CoreError::Unsupported(
            "missing /Root in original PDF xref stream".to_owned(),
        ));
    }
    if let Some(info) = dict_get(&doc.trailer, "Info") {
        xref_dict.push(("Info".to_owned(), info.clone()));
    }
    if let Some(id) = dict_get(&doc.trailer, "ID") {
        xref_dict.push(("ID".to_owned(), id.clone()));
    }
    xref_dict.push(("Prev".to_owned(), PdfObject::Int(doc.startxref as i64)));
    xref_dict.push((
        "Length".to_owned(),
        PdfObject::Int(stream_bytes.len() as i64),
    ));

    out.extend_from_slice(format!("{xref_obj_num} 0 obj\n").as_bytes());
    write_pdf_object(out, &PdfObject::Dict(xref_dict));
    out.extend_from_slice(b"\nstream\n");
    out.extend_from_slice(&stream_bytes);
    out.extend_from_slice(
        format!("\nendstream\nendobj\nstartxref\n{new_xref_offset}\n%%EOF\n").as_bytes(),
    );
    Ok(())
}

fn group_consecutive(sorted: &[(u32, u16, usize)]) -> Vec<&[(u32, u16, usize)]> {
    let mut groups = Vec::new();
    let mut start = 0usize;
    while start < sorted.len() {
        let mut end = start + 1;
        while end < sorted.len() && sorted[end].0 == sorted[end - 1].0 + 1 {
            end += 1;
        }
        groups.push(&sorted[start..end]);
        start = end;
    }
    groups
}

fn write_indirect_object(out: &mut Vec<u8>, obj_num: u32, gen_num: u16, obj: &PdfObject) {
    out.extend_from_slice(format!("{obj_num} {gen_num} obj\n").as_bytes());
    write_pdf_object(out, obj);
    out.extend_from_slice(b"\nendobj\n");
}

fn write_pdf_object(out: &mut Vec<u8>, obj: &PdfObject) {
    match obj {
        PdfObject::Null => out.extend_from_slice(b"null"),
        PdfObject::Bool(true) => out.extend_from_slice(b"true"),
        PdfObject::Bool(false) => out.extend_from_slice(b"false"),
        PdfObject::Int(n) => out.extend_from_slice(n.to_string().as_bytes()),
        PdfObject::Real(f) => out.extend_from_slice(format_real(*f).as_bytes()),
        PdfObject::Str(bytes) => write_pdf_string(out, bytes),
        PdfObject::Name(name) => write_pdf_name(out, name),
        PdfObject::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_pdf_object(out, item);
            }
            out.push(b']');
        }
        PdfObject::Dict(entries) => {
            out.extend_from_slice(b"<<");
            for (k, v) in entries {
                out.push(b'\n');
                write_pdf_name(out, k);
                out.push(b' ');
                write_pdf_object(out, v);
            }
            out.extend_from_slice(b"\n>>");
        }
        PdfObject::Stream { dict, data } => {
            write_pdf_object(out, &PdfObject::Dict(dict.clone()));
            out.extend_from_slice(b"\nstream\n");
            out.extend_from_slice(data);
            out.extend_from_slice(b"\nendstream");
        }
        PdfObject::Ref(num, gen_num) => {
            out.extend_from_slice(format!("{num} {gen_num} R").as_bytes());
        }
    }
}

fn format_real(val: f64) -> String {
    if !val.is_finite() || val == 0.0 {
        return "0".to_owned();
    }
    let s = format!("{val:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn write_pdf_name(out: &mut Vec<u8>, name: &str) {
    out.push(b'/');
    for &b in name.as_bytes() {
        let needs_escape = !(0x21..=0x7E).contains(&b)
            || matches!(
                b,
                b'#' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
            );
        if needs_escape {
            out.extend_from_slice(format!("#{b:02X}").as_bytes());
        } else {
            out.push(b);
        }
    }
}

fn write_pdf_string(out: &mut Vec<u8>, bytes: &[u8]) {
    let is_utf16_bom = bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF;
    let is_clean_ascii = !is_utf16_bom
        && bytes
            .iter()
            .all(|&b| (0x20..=0x7E).contains(&b) || matches!(b, b'\n' | b'\r' | b'\t'));

    if is_clean_ascii {
        out.push(b'(');
        for &b in bytes {
            match b {
                b'\\' => out.extend_from_slice(b"\\\\"),
                b'(' => out.extend_from_slice(b"\\("),
                b')' => out.extend_from_slice(b"\\)"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\t' => out.extend_from_slice(b"\\t"),
                other => out.push(other),
            }
        }
        out.push(b')');
    } else {
        out.push(b'<');
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for &b in bytes {
            out.push(HEX[(b >> 4) as usize]);
            out.push(HEX[(b & 0x0F) as usize]);
        }
        out.push(b'>');
    }
}
