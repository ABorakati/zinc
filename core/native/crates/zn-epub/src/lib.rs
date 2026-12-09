// SPDX-License-Identifier: MIT OR Apache-2.0
//! Clean-room pure-Rust ZIP, EPUB 2/3, and HTML web-snapshot reader & sanitizer.
//!
//! Designed to compile cleanly on both native targets and `wasm32-unknown-unknown`
//! with zero `unsafe` code and zero OS filesystem dependencies.

#![forbid(unsafe_code)]

use thiserror::Error;

pub mod epub;
pub mod snapshot;
pub mod zip;

/// Error type returned by ZIP, EPUB, and resource parsing operations.
#[derive(Debug, Error)]
pub enum EpubError {
    #[error("ZIP error: {0}")]
    Zip(String),
    #[error("ZIP path error: {0}")]
    ZipPath(String),
    #[error("ZIP safety limit exceeded: {0}")]
    ZipBomb(String),
    #[error("EPUB error: {0}")]
    Epub(String),
    #[error("entry not found: {0}")]
    NotFound(String),
    #[error("chapter index out of bounds: {0}")]
    ChapterOutOfBounds(usize),
}

pub use epub::{
    EPUB_CHAPTER_CSP, EpubBook, EpubManifestItem, EpubMetadata, EpubSpineItem, EpubSummary,
    EpubTocEntry, PageProgressionDirection, RenderChapterOptions, RenderedEpubChapter,
    SanitizedChapterBody, guess_mime_type_for_path, parse_epub, parse_epub_from_archive,
    parse_epub_with_limits,
};
pub use snapshot::{
    DecodedSnapshot, HtmlAttribute, HtmlToken, SNAPSHOT_CSP, SnapshotSanitizeOptions,
    SnapshotSanitizeResult, decode_html_entities, decode_snapshot_bytes, escape_html_attr,
    escape_html_text, is_safe_url, sanitize_css_text, sanitize_snapshot_html, serialize_start_tag,
    tokenize_html,
};
pub use zip::{
    ZipArchive, ZipEntryInfo, ZipLimits, normalize_zip_path, resolve_zip_relative_path,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip::test_zip::{TestZipEntry, build_zip};

    // -----------------------------------------------------------------------
    // ZIP Reader, Path Normalization & Zip-Bomb Tests
    // -----------------------------------------------------------------------

    #[test]
    fn zip_reads_stored_and_deflated_entries_and_verifies_crc() {
        let long_text = "Zinc pure-Rust EPUB reader test payload.\n".repeat(64);
        let bytes = build_zip(&[
            TestZipEntry::stored("mimetype", b"application/epub+zip"),
            TestZipEntry::deflated("OEBPS/hello.txt", long_text.as_bytes()),
        ]);

        let archive = ZipArchive::from_bytes(bytes).expect("open valid zip");
        assert_eq!(archive.list(), vec!["mimetype", "OEBPS/hello.txt"]);
        assert!(archive.has("mimetype"));
        assert!(archive.has("OEBPS/hello.txt"));
        assert!(!archive.has("missing.txt"));
        assert_eq!(
            archive.read_text("mimetype").unwrap(),
            "application/epub+zip"
        );
        assert_eq!(archive.read_text("OEBPS/hello.txt").unwrap(), long_text);

        // Corrupted CRC-32 must be rejected.
        let bad_crc_zip = build_zip(&[TestZipEntry {
            name: "bad.txt",
            data: b"hello world",
            deflate: true,
            forged_uncompressed_size: None,
            forged_crc32: Some(0xDEAD_BEEF),
        }]);
        let bad_archive = ZipArchive::from_bytes(bad_crc_zip).unwrap();
        let err = bad_archive.read_bytes("bad.txt").unwrap_err();
        assert!(matches!(err, EpubError::Zip(msg) if msg.contains("CRC-32")));
    }

    #[test]
    fn zip_path_normalization_and_relative_resolution_block_escapes() {
        assert_eq!(
            normalize_zip_path("OEBPS/./text/ch1.xhtml").unwrap(),
            "OEBPS/text/ch1.xhtml"
        );
        assert_eq!(
            normalize_zip_path(r"OEBPS\images\cover.png").unwrap(),
            "OEBPS/images/cover.png"
        );

        for bad in [
            "",
            "/",
            "/etc/passwd",
            r"\Windows\System32",
            "C:/secret.txt",
            "d:\\secret.txt",
            "../escape.txt",
            "OEBPS/../../escape.txt",
            "OEBPS/file\0.txt",
            "././",
        ] {
            assert!(
                matches!(normalize_zip_path(bad), Err(EpubError::ZipPath(_))),
                "expected ZipPath error for {bad:?}"
            );
        }

        assert_eq!(
            resolve_zip_relative_path("OEBPS/text/ch1.xhtml", "../images/cover.png").unwrap(),
            "OEBPS/images/cover.png"
        );
        assert_eq!(
            resolve_zip_relative_path("OEBPS/text/ch1.xhtml", "/OEBPS/style.css").unwrap(),
            "OEBPS/style.css"
        );
        assert!(matches!(
            resolve_zip_relative_path("OEBPS/text/ch1.xhtml", "../../../etc/passwd"),
            Err(EpubError::ZipPath(_))
        ));
        assert!(matches!(
            resolve_zip_relative_path("OEBPS/ch1.xhtml", "C:/evil.css"),
            Err(EpubError::ZipPath(_))
        ));

        // Archive containing a traversal entry must be rejected on open.
        let evil_zip = build_zip(&[TestZipEntry::stored("../pwn.txt", b"nope")]);
        assert!(matches!(
            ZipArchive::from_bytes(evil_zip),
            Err(EpubError::ZipPath(_))
        ));
    }

    #[test]
    fn zip_bomb_guards_reject_oversized_and_forged_deflate_streams() {
        // 1. Declared size exceeds limit.
        let big = vec![b'A'; 4096];
        let zip_bytes = build_zip(&[TestZipEntry::deflated("big.txt", &big)]);
        let tight_limits = ZipLimits {
            max_entry_bytes: 1024,
            max_total_uncompressed_bytes: 2048,
            max_entries: 10,
        };
        assert!(matches!(
            ZipArchive::from_bytes_with_limits(zip_bytes.clone(), tight_limits),
            Err(EpubError::ZipBomb(_))
        ));

        // 2. Forged header claiming 16 bytes while deflate stream actually inflates to 64 KiB!
        let bomb_payload = vec![0u8; 64 * 1024];
        let forged_zip = build_zip(&[TestZipEntry {
            name: "bomb.bin",
            data: &bomb_payload,
            deflate: true,
            forged_uncompressed_size: Some(16),
            forged_crc32: None,
        }]);
        let archive = ZipArchive::from_bytes_with_limits(
            forged_zip,
            ZipLimits {
                max_entry_bytes: 1024,
                max_total_uncompressed_bytes: 4096,
                max_entries: 10,
            },
        )
        .expect("header claims 16 bytes so CD passes");
        assert!(matches!(
            archive.read_bytes("bomb.bin"),
            Err(EpubError::ZipBomb(_))
        ));
    }

    // -----------------------------------------------------------------------
    // Synthetic EPUB 3 (Nav XHTML) & EPUB 2 (NCX) Tests
    // -----------------------------------------------------------------------

    fn build_synthetic_epub3() -> Vec<u8> {
        let container_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/package.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

        let opf_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Atlas of Quiet Paper</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:creator>Grace Hopper</dc:creator>
    <dc:language>en</dc:language>
    <dc:identifier>urn:isbn:9780000000001</dc:identifier>
    <dc:publisher>Zinc Press</dc:publisher>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="cover" href="images/cover.png" media-type="image/png" properties="cover-image"/>
    <item id="css" href="styles/book.css" media-type="text/css"/>
    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine page-progression-direction="ltr">
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#;

        let nav_xhtml = br#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body>
  <nav epub:type="landmarks"><ol><li><a href="text/ch1.xhtml">Start</a></li></ol></nav>
  <nav epub:type="toc">
    <h1>Contents</h1>
    <ol>
      <li>
        <a href="text/ch1.xhtml">1. Foundations</a>
        <ol>
          <li><a href="text/ch1.xhtml#sec1-1">1.1 Typography</a></li>
        </ol>
      </li>
      <li><a href="text/ch2.xhtml">2. Synthesis</a></li>
    </ol>
  </nav>
</body>
</html>"#;

        let ch1_xhtml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml">
<head>
  <title>Foundations</title>
  <link rel="stylesheet" href="../styles/book.css"/>
  <script>window.pwned = true;</script>
</head>
<body>
  <a id="top" />
  <h1 id="sec1-1" onclick="evil()">Foundations</h1>
  <p>Read <a href="ch2.xhtml#end">Chapter 2</a> or <a href="javascript:alert(1)">bad link</a>.</p>
  <img src="../images/cover.png" onerror="alert(2)" alt="Cover"/>
</body>
</html>"#;

        let ch2_xhtml = br#"<html xmlns="http://www.w3.org/1999/xhtml">
<body><h1 id="end">Synthesis</h1><p>Final thoughts.</p></body>
</html>"#;

        let css = b"body { color: #222; background: url(../images/cover.png); width: expression(alert(1)); }";
        let fake_png = b"\x89PNG\r\n\x1a\nfake-png-bytes";

        build_zip(&[
            TestZipEntry::stored("mimetype", b"application/epub+zip"),
            TestZipEntry::stored("META-INF/container.xml", container_xml),
            TestZipEntry::deflated("OEBPS/package.opf", opf_xml),
            TestZipEntry::deflated("OEBPS/nav.xhtml", nav_xhtml),
            TestZipEntry::deflated("OEBPS/text/ch1.xhtml", ch1_xhtml),
            TestZipEntry::deflated("OEBPS/text/ch2.xhtml", ch2_xhtml),
            TestZipEntry::deflated("OEBPS/styles/book.css", css),
            TestZipEntry::stored("OEBPS/images/cover.png", fake_png),
        ])
    }

    #[test]
    fn epub3_parses_metadata_nav_toc_cover_and_renders_sanitized_chapter() {
        let book = parse_epub(build_synthetic_epub3()).expect("parse EPUB 3");
        assert_eq!(book.version, "3.0");
        assert_eq!(book.metadata.title, "Atlas of Quiet Paper");
        assert_eq!(book.metadata.creators, vec!["Ada Lovelace", "Grace Hopper"]);
        assert_eq!(book.metadata.language.as_deref(), Some("en"));
        assert_eq!(
            book.metadata.identifier.as_deref(),
            Some("urn:isbn:9780000000001")
        );
        assert_eq!(book.cover_href.as_deref(), Some("OEBPS/images/cover.png"));
        assert_eq!(book.page_progression_direction, PageProgressionDirection::Ltr);

        // Nested EPUB 3 Nav TOC (must select epub:type="toc", not landmarks)
        assert_eq!(book.toc.len(), 2);
        assert_eq!(book.toc[0].label, "1. Foundations");
        assert_eq!(book.toc[0].spine_index, Some(0));
        assert_eq!(book.toc[0].children.len(), 1);
        assert_eq!(book.toc[0].children[0].label, "1.1 Typography");
        assert_eq!(book.toc[0].children[0].fragment.as_deref(), Some("sec1-1"));
        assert_eq!(book.toc[1].label, "2. Synthesis");
        assert_eq!(book.toc[1].spine_index, Some(1));

        // Spine titles backfilled from TOC
        assert_eq!(book.spine[0].title.as_deref(), Some("1. Foundations"));
        assert_eq!(book.spine[1].title.as_deref(), Some("2. Synthesis"));

        // Safe resource lookup
        let (cover_bytes, cover_mime) = book
            .read_resource_with_mime("OEBPS/images/cover.png")
            .expect("read cover");
        assert_eq!(cover_mime, "image/png");
        assert!(cover_bytes.starts_with(b"\x89PNG"));
        assert!(matches!(
            book.read_resource("../../etc/passwd"),
            Err(EpubError::ZipPath(_))
        ));

        // Standalone sanitized chapter rendering
        let rendered = book
            .render_chapter(0, &RenderChapterOptions::default())
            .expect("render ch1");
        assert_eq!(rendered.title, "1. Foundations");
        assert!(rendered.html.contains(EPUB_CHAPTER_CSP));
        assert!(rendered.html.contains("<a id=\"top\"></a>"));
        assert!(rendered.html.contains("data-zinc-epub-href=\"OEBPS/text/ch2.xhtml\""));
        assert!(rendered.html.contains("data-zinc-epub-fragment=\"end\""));
        assert!(rendered.html.contains("data:image/png;base64,"));
        assert!(rendered.html.contains("data:text/css;base64,"));
        assert!(!rendered.html.contains("window.pwned"));
        assert!(!rendered.html.contains("onclick"));
        assert!(!rendered.html.contains("onerror"));
        assert!(!rendered.html.contains("javascript:alert"));
    }

    #[test]
    fn epub2_parses_ncx_nested_toc_and_meta_cover() {
        let container_xml = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;
        let opf_xml = br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Classic Treatise</dc:title>
    <dc:creator>Alan Turing</dc:creator>
    <meta name="cover" content="cover-img"/>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="cover-img" href="cover.jpg" media-type="image/jpeg"/>
    <item id="c1" href="ch1.html" media-type="application/xhtml+xml"/>
    <item id="c2" href="ch2.html" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="c1"/>
    <itemref idref="c2"/>
  </spine>
</package>"#;
        let ncx_xml = br#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Part I</text></navLabel>
      <content src="ch1.html"/>
      <navPoint id="np1a" playOrder="2">
        <navLabel><text>Section 1A</text></navLabel>
        <content src="ch1.html#s1a"/>
      </navPoint>
    </navPoint>
    <navPoint id="np2" playOrder="3">
      <navLabel><text>Part II</text></navLabel>
      <content src="ch2.html"/>
    </navPoint>
  </navMap>
</ncx>"#;
        let ch1 = b"<html><body><h1 id=\"s1a\">Part I</h1><p>Body text</p><iframe src=\"https://evil.test\"></iframe></body></html>";
        let ch2 = b"<html><body><h1>Part II</h1></body></html>";

        let bytes = build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", container_xml),
            TestZipEntry::deflated("content.opf", opf_xml),
            TestZipEntry::deflated("toc.ncx", ncx_xml),
            TestZipEntry::stored("cover.jpg", b"\xff\xd8\xff\xe0"),
            TestZipEntry::deflated("ch1.html", ch1),
            TestZipEntry::deflated("ch2.html", ch2),
        ]);

        let book = parse_epub(bytes).expect("parse EPUB 2");
        assert_eq!(book.version, "2.0");
        assert_eq!(book.cover_href.as_deref(), Some("cover.jpg"));
        assert_eq!(book.toc.len(), 2);
        assert_eq!(book.toc[0].label, "Part I");
        assert_eq!(book.toc[0].children.len(), 1);
        assert_eq!(book.toc[0].children[0].label, "Section 1A");
        assert_eq!(book.toc[0].children[0].fragment.as_deref(), Some("s1a"));
        assert_eq!(book.toc[1].label, "Part II");
        assert_eq!(book.toc[1].spine_index, Some(1));

        let sanitized = book
            .sanitize_chapter_body(0, |path, _frag, _is_anchor| Some(format!("/res/{path}")))
            .expect("sanitize body");
        assert!(sanitized.body_html.contains("Body text"));
        assert!(!sanitized.body_html.contains("iframe"));
    }

    // -----------------------------------------------------------------------
    // Snapshot Charset Decoding & Hardened HTML Sanitization Tests
    // -----------------------------------------------------------------------

    #[test]
    fn snapshot_decodes_bom_header_and_meta_charsets() {
        // UTF-8 BOM
        let utf8_bom = b"\xEF\xBB\xBF<p>Caf\xc3\xa9</p>";
        let d1 = decode_snapshot_bytes(utf8_bom, None);
        assert_eq!(d1.charset, "utf-8");
        assert_eq!(d1.html, "<p>Café</p>");

        // UTF-16LE BOM
        let mut utf16le = vec![0xFF, 0xFE];
        for cu in "<p>Hi</p>".encode_utf16() {
            utf16le.extend_from_slice(&cu.to_le_bytes());
        }
        let d2 = decode_snapshot_bytes(&utf16le, None);
        assert_eq!(d2.charset, "utf-16le");
        assert_eq!(d2.html, "<p>Hi</p>");

        // HTTP Content-Type windows-1252 (0x80 -> €, 0x93/0x94 -> curly quotes)
        let win1252 = b"<p>Price: \x8010 \x93ok\x94</p>";
        let d3 = decode_snapshot_bytes(win1252, Some("text/html; charset=windows-1252"));
        assert_eq!(d3.charset, "windows-1252");
        assert_eq!(d3.html, "<p>Price: €10 \u{201c}ok\u{201d}</p>");

        // HTML `<meta charset="iso-8859-1">`
        let meta_latin1 = b"<html><head><meta charset=\"iso-8859-1\"></head><body>Caf\xe9</body></html>";
        let d4 = decode_snapshot_bytes(meta_latin1, None);
        assert_eq!(d4.charset, "iso-8859-1");
        assert!(d4.html.contains("Café"));
    }

    #[test]
    fn snapshot_sanitizer_strips_xss_vectors_and_injects_csp() {
        let hostile = r#"<!doctype html>
<html>
<head>
  <title>Clinical &amp; Study</title>
  <base href="https://attacker.example/">
  <meta http-equiv="refresh" content="0;url=https://attacker.example">
  <meta http-equiv="Content-Security-Policy" content="default-src * 'unsafe-inline' 'unsafe-eval'">
  <link rel="canonical" href="https://journal.example/paper">
  <style>
    body { color: #222; width: expression(alert(1)); -moz-binding: url("xbl.xml"); }
    .bg { background: url("javascript:alert(2)"); }
    @import url("javascript:alert(3)");
  </style>
  <script>alert("xss1")</script>
</head>
<body onload="alert('xss2')">
  <p>Safe text — 日本語 🧪</p>
  <img/onerror=alert(3) src="data:image/png;base64,iVBORw0KGgo=">
  <img src="data:text/html,<script>alert(4)</script>">
  <a href="&#x6a;&#x61;vascript:alert(5)">obfuscated js</a>
  <a href="vbscript:msgbox(1)">vbs</a>
  <a href="https://example.org/doc">external</a>
  <iframe src="https://evil.example" srcdoc="<script>alert(6)</script>"><p>nested</p></iframe>
  <object data="evil.swf"></object>
  <embed src="evil.swf">
  <applet code="Evil.class"></applet>
  <div style="background: url(  j&#x09;avascript:alert(7)); height: expression(1+1)">styled</div>
  <noscript><p onclick="bad()">Fallback works</p></noscript>
</body>
</html>"#;

        let res = sanitize_snapshot_html(hostile, &SnapshotSanitizeOptions::default());
        assert_eq!(res.title.as_deref(), Some("Clinical & Study"));
        assert_eq!(
            res.canonical_url.as_deref(),
            Some("https://journal.example/paper")
        );
        assert_eq!(res.stripped_scripts, 1);
        assert!(res.stripped_handlers >= 3);
        assert!(res.blocked_urls >= 4);

        // Must preserve safe content & UTF-8
        assert!(res.html.contains("Safe text — 日本語 🧪"));
        assert!(res.html.contains("data:image/png;base64,iVBORw0KGgo="));
        assert!(res.html.contains("Fallback works"));
        assert!(res.html.contains("target=\"_blank\""));
        assert!(res.html.contains("rel=\"noopener noreferrer\""));
        assert!(res.html.contains(SNAPSHOT_CSP));

        // Must strip all dangerous elements, attributes, URLs, and CSS vectors
        for forbidden in [
            "<script",
            "xss1",
            "xss2",
            "onload",
            "onerror",
            "onclick",
            "<iframe",
            "srcdoc",
            "<object",
            "<embed",
            "<applet",
            "<base",
            "http-equiv=\"refresh\"",
            "unsafe-eval",
            "javascript:",
            "vbscript:",
            "data:text/html",
            "expression(",
            "-moz-binding",
        ] {
            assert!(
                !res.html.to_ascii_lowercase().contains(forbidden),
                "forbidden pattern {forbidden:?} survived sanitization:\n{}",
                res.html
            );
        }

        // Fragment without <head> still receives strict CSP meta tag
        let frag = sanitize_snapshot_html("<p onclick=\"x()\">hi</p>", &SnapshotSanitizeOptions::default());
        assert!(frag.html.contains(SNAPSHOT_CSP));
        assert!(!frag.html.contains("onclick"));
    }

    #[test]
    fn snapshot_srcset_keeps_data_image_with_comma_and_drops_javascript() {
        let html = r#"<img srcset="data:image/png;base64,AAAA 1x, javascript:alert(1) 2x, https://example.com/hi.png 3x">"#;
        let res = sanitize_snapshot_html(html, &SnapshotSanitizeOptions::default());
        assert_eq!(res.blocked_urls, 1);
        assert!(res.html.contains("data:image/png;base64,AAAA 1x"));
        assert!(res.html.contains("https://example.com/hi.png 3x"));
        assert!(!res.html.to_ascii_lowercase().contains("javascript:"));
    }

    #[test]
    fn zip64_eocd_and_extra_field_roundtrip() {
        // Construct a minimal ZIP64 archive using 0xFFFF / 0xFFFFFFFF sentinels.
        let payload = b"zip64 payload";
        let crc = crc32fast::hash(payload);
        let name = b"OEBPS/z64.txt";

        let mut out = Vec::new();
        // Local file header at offset 0
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes()); // version needed (4.5 for ZIP64)
        out.extend_from_slice(&(1u16 << 11).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(payload);

        let cd_offset = out.len() as u64;
        // ZIP64 extra field with uncompressed_size, compressed_size, local_header_offset
        let mut z64_extra = Vec::new();
        z64_extra.extend_from_slice(&0x0001u16.to_le_bytes());
        z64_extra.extend_from_slice(&24u16.to_le_bytes());
        z64_extra.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        z64_extra.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        z64_extra.extend_from_slice(&0u64.to_le_bytes());

        // Central Directory header with 0xFFFFFFFF sentinels
        let mut cd = Vec::new();
        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&45u16.to_le_bytes());
        cd.extend_from_slice(&45u16.to_le_bytes());
        cd.extend_from_slice(&(1u16 << 11).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&u32::MAX.to_le_bytes());
        cd.extend_from_slice(&u32::MAX.to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&(z64_extra.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&u32::MAX.to_le_bytes());
        cd.extend_from_slice(name);
        cd.extend_from_slice(&z64_extra);

        let cd_size = cd.len() as u64;
        out.extend_from_slice(&cd);

        // ZIP64 EOCD record (56 bytes)
        let zip64_eocd_offset = out.len() as u64;
        out.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
        out.extend_from_slice(&44u64.to_le_bytes()); // size of remaining record
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u64.to_le_bytes()); // entries on disk
        out.extend_from_slice(&1u64.to_le_bytes()); // total entries
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());

        // ZIP64 EOCD locator (20 bytes)
        out.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&zip64_eocd_offset.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());

        // Standard EOCD (22 bytes) with sentinels
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&u16::MAX.to_le_bytes());
        out.extend_from_slice(&u16::MAX.to_le_bytes());
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());

        let archive = ZipArchive::from_bytes(out).expect("parse ZIP64 archive");
        assert_eq!(archive.read_text("OEBPS/z64.txt").unwrap(), "zip64 payload");
    }
}
