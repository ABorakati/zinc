#![cfg(feature = "pdf-hayro")]

//! Regression tests for Zinc's vendored `hayro 0.10` safety limits, codec bomb guards,
//! path-handling fixes, and CJK Type0 codespace stepping.

use std::io::Write;
use std::sync::Arc;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Function, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro_syntax::Pdf;
use hayro_syntax::object::{Object, ObjectIdentifier, Stream};
use kurbo::{Affine, BezPath, PathEl, Point, Rect};

/// Build a valid single-page PDF from a list of `(body_bytes)` indirect objects.
/// Object `root_id` (1-based) is used as the catalog.
fn build_pdf(objects: &[Vec<u8>], root_id: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn stream_obj(dict_entries: &str, raw_data: &[u8]) -> Vec<u8> {
    let mut obj = format!("<< {dict_entries} /Length {} >>\nstream\n", raw_data.len()).into_bytes();
    obj.extend_from_slice(raw_data);
    obj.extend_from_slice(b"\nendstream");
    obj
}

#[derive(Default)]
struct RecordingDevice {
    paths: Vec<BezPath>,
    glyph_codes: Vec<(u32, Option<String>)>,
    decoded_images: usize,
}

impl<'a> Device<'a> for RecordingDevice {
    fn draw_path(&mut self, path: &BezPath, _: DrawProps<'a>, _: &DrawMode) {
        self.paths.push(path.clone());
    }

    fn push_clip_path(&mut self, _: &ClipPath) {}

    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }

    fn draw_glyph_run(&mut self, glyph_run: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {
        for glyph in glyph_run.glyphs() {
            let text = glyph.as_unicode().map(|u| match u {
                BfString::Char(c) => c.to_string(),
                BfString::String(s) => s,
            });
            self.glyph_codes.push((glyph.char_code(), text));
        }
    }

    fn draw_image(&mut self, image: Image<'a, '_>, _: ImageDrawProps<'a>) {
        if let Image::Raster(raster) = image {
            raster.with_rgba(|_, _| self.decoded_images += 1, None);
        }
    }

    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

fn run_page(pdf_bytes: Vec<u8>) -> RecordingDevice {
    let pdf = Pdf::new(Arc::new(pdf_bytes)).expect("synthetic PDF must parse");
    let pages = pdf.pages();
    let page = &pages[0];
    let cache = InterpreterCache::new();
    let settings = InterpreterSettings::default();
    let media_box = page.media_box();
    let bbox = Rect::new(
        media_box.x0,
        media_box.y0,
        media_box.x1,
        media_box.y1,
    );
    let mut context = Context::new(Affine::IDENTITY, bbox, &cache, pdf.xref(), settings);
    let mut device = RecordingDevice::default();
    interpret_page(page, &mut context, &mut device);
    device
}

/// Codestream of a 4 x 16,777,216 JPX image in 4 x 4 tiles (4 million tiles, exceeding the
/// 16-bit ISO/IEC 15444-1 Annex A.4.2 `Isot` limit of 65,535).
const FOUR_MILLION_TILES_JPX: [u8; 126] = [
    0xff, 0x4f, 0xff, 0x51, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x01, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x01, 0xff, 0x52, 0x00,
    0x0c, 0x00, 0x00, 0x00, 0x01, 0x00, 0x02, 0x04, 0x04, 0x00, 0x01, 0xff, 0x5c, 0x00, 0x0a, 0x40,
    0x40, 0x48, 0x48, 0x50, 0x48, 0x48, 0x50, 0xff, 0x90, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x35, 0x00, 0x01, 0xff, 0x93, 0xc3, 0xe7, 0x04, 0x07, 0x2f, 0xc7, 0xda, 0x05, 0x1f, 0x68, 0x15,
    0xfb, 0x01, 0x00, 0x01, 0x8f, 0x01, 0x8f, 0x05, 0x81, 0xcf, 0xc0, 0x12, 0x7e, 0x00, 0x90, 0xfb,
    0x40, 0x80, 0x07, 0x73, 0xea, 0xef, 0x07, 0x9b, 0x4a, 0x6f, 0x07, 0xad, 0xff, 0xd9,
];

#[test]
fn ascii85_zero_run_bomb_is_bounded() {
    // Compress 68 MiB of `z` (which expands 4x to 272 MiB > 256 MiB cap in ASCII85Decode) into
    // a tiny FlateDecode -> ASCII85Decode filter chain so the PDF itself stays a few KB.
    let target_z_count = hayro_syntax::MAX_DECODED_STREAM_LEN / 4 + 1024;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    let chunk = vec![b'z'; 64 * 1024];
    let mut remaining = target_z_count;
    while remaining > 0 {
        let n = remaining.min(chunk.len());
        encoder.write_all(&chunk[..n]).unwrap();
        remaining -= n;
    }
    encoder.write_all(b"~>").unwrap();
    let compressed = encoder.finish().unwrap();

    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>".to_vec(),
        // PDF applies `/Filter` left-to-right: inflate first to recover the `z...~>` ASCII85 stream,
        // then decode ASCII85 (which expands 4x past MAX_DECODED_STREAM_LEN and must be capped).
        stream_obj("/Filter [/FlateDecode /ASCII85Decode]", &compressed),
    ];
    let pdf = Pdf::new(Arc::new(build_pdf(&objects, 1))).expect("PDF should parse");
    let stream: Stream<'_> = pdf
        .xref()
        .get(ObjectIdentifier::new(4, 0))
        .expect("bomb stream object");
    let decoded = stream.decoded_data().expect("bounded decode should succeed");
    assert_eq!(decoded.len(), hayro_syntax::MAX_DECODED_STREAM_LEN);
}

#[test]
fn jpx_four_million_tiles_bomb_is_skipped_safely() {
    let content = b"q 10 0 0 10 0 0 cm /Im0 Do Q";
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream_obj("", content),
        stream_obj(
            "/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /JPXDecode",
            &FOUR_MILLION_TILES_JPX,
        ),
    ];
    let device = run_page(build_pdf(&objects, 1));
    assert_eq!(device.decoded_images, 0);
}

#[test]
fn re_followed_by_line_to_starts_at_rect_corner() {
    let content = b"10 20 30 40 re 80 90 l S";
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R >>".to_vec(),
        stream_obj("", content),
    ];
    let device = run_page(build_pdf(&objects, 1));
    assert_eq!(device.paths.len(), 1);
    let els = device.paths[0].elements();
    let close_idx = els
        .iter()
        .position(|el| matches!(el, PathEl::ClosePath))
        .expect("rectangle must end with ClosePath");
    assert_eq!(els.get(close_idx + 1), Some(&PathEl::MoveTo(Point::new(10.0, 20.0))));
    assert_eq!(els.get(close_idx + 2), Some(&PathEl::LineTo(Point::new(80.0, 90.0))));
}

#[test]
fn oversized_type0_sampled_function_is_rejected() {
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>".to_vec(),
        stream_obj(
            "/FunctionType 0 /Domain [0 1 0 1] /Range [0 1] /Size [65536 65536] /BitsPerSample 8",
            &[0_u8; 4],
        ),
    ];
    let pdf = Pdf::new(Arc::new(build_pdf(&objects, 1))).expect("PDF should parse");
    let obj: Object<'_> = pdf
        .xref()
        .get(ObjectIdentifier::new(4, 0))
        .expect("function object");
    assert!(Function::new(&obj).is_none());
}

#[test]
fn cjk_type0_unmapped_code_steps_by_codespace_length() {
    // 2-byte codespace `<0000> <FFFF>` where `<505E>` is unmapped and `<3092>` maps to CID 1.
    // A buggy 1-byte step would read `5E 30` next and lose `<3092>` completely.
    let cmap = br#"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> def
/CMapName /StepTest-H def
/CMapType 1 def
/WMode 0 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
1 begincidrange
<3092> <3092> 1
endcidrange
endcmap
CMapName currentdict /CMap defineresource pop
end
end"#;
    let to_unicode = br#"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /StepTest-UCS def
/CMapType 2 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
1 beginbfchar
<3092> <0041>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end"#;
    let content = b"BT /F0 12 Tf 10 10 Td <505E3092> Tj ET";
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Font << /F0 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream_obj("", content),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /Helvetica /Encoding 7 0 R /ToUnicode 8 0 R /DescendantFonts [6 0 R] >>".to_vec(),
        b"<< /Type /Font /Subtype /CIDFontType0 /BaseFont /Helvetica /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 9 0 R >>".to_vec(),
        stream_obj("/Type /CMap /CMapName /StepTest-H", cmap),
        stream_obj("", to_unicode),
        b"<< /Type /FontDescriptor /FontName /Helvetica /Flags 4 /FontBBox [0 0 1000 1000] /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 >>".to_vec(),
    ];
    let device = run_page(build_pdf(&objects, 1));
    assert_eq!(device.glyph_codes.len(), 2);
    assert_eq!(device.glyph_codes[0].0, 0x505E);
    assert_eq!(device.glyph_codes[1], (0x3092, Some("A".to_string())));
}
