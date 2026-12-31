//! Pure-Rust Property-Based Fuzz Testing Suite for Zinc (`gpui-rs`).
//!
//! Zero external fuzzing crate dependencies: uses a clean, deterministic `Rng64` (`xorshift64*`)
//! driven by environment variables:
//! - `ZN_FUZZ_RUNS`: cases per target (default `200` for fast `cargo test`; `5000+` in nightly CI)
//! - `ZN_FUZZ_SEED`: explicit `u64` seed (decimal or `0x...` hex), or `random` for a fresh wall-clock
//!   seed (the nightly fuzz workflow). Unset or empty: a fixed seed, so ordinary `cargo test` and PR
//!   CI runs give the same result every time and a new crash cannot appear by chance on an unrelated PR.
//! - `ZN_FUZZ_CASE`: optional single case index to replay an exact failure in O(1).
//!
//! Any panic or assertion failure prints:
//! ```text
//! [fuzz] FAILED <target>
//!   replay: ZN_FUZZ_SEED=<seed> ZN_FUZZ_CASE=<i> ...
//! ```
//! matching `.github/workflows/fuzz-nightly.yml`'s failure-seed collector.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hayro::hayro_syntax::Pdf;
use serde_json::{json, Value};
use zn_test_fixtures::fuzz::{self, Rng64};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
use zn_cite::{
    hayagriva_clear_cache, hayagriva_format_doc_json, hayagriva_format_json, hayagriva_preview_json,
};
use zn_cite_runtime::{generate_bbt_citekey, zotero_item_to_csl_json, CiteRuntime};
use zn_cite_format::{CiteOutputFormat, CiteRuntimeEngine};
use zn_db::db::attachments::resolve_stored_path_with_base;
use zn_notes::sanitize::{
    decode_html_entities, escape_html_attr, escape_html_text, is_safe_href, is_safe_img_src,
};
use zn_notes::{
    batch_html_to_markdown_json, html_to_markdown, is_simple_note_html, markdown_to_html,
    note_plain_text_and_title,
};
use zn_pdf_annot::{read_pdf_annotations_json, write_pdf_annotations_json};
use zn_sync::websync::webdav::{FileProperties, WebDavStorage};
use zn_sync::websync::zip::{write_zip, ZipWriteEntry};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_reader::pdf_engine::{rasterize_first_page_thumb, rasterize_first_page_thumb_from_path};
use zn_ui_reader::pdf_engine::{
    extract_single_page_pdf_bytes, register_memory_pdf, unregister_memory_pdf, PdfDocumentData,
};
use zn_ui_theme::bidi::{
    auto_bidi, base_dir, bidi_isolate, block_align, block_dir, field_direction, is_ltr_char,
    is_rtl, is_rtl_char, is_rtl_language, language_to_iso6391, safe_truncate_chars, Dir, FieldDir,
};
use zn_wasm_runtime::io_bridge::{export_items, import_text_auto};
use zn_wasm_runtime::plugins::PluginHostRuntime;

// Directly compile and fuzz the real `zn-gpui-app::layout_editor` state machine without adding
// extra Cargo dependencies.
#[allow(dead_code, unused_imports)]
#[path = "../../zn-gpui-app/src/layout_editor.rs"]
mod layout_editor;

use layout_editor::{DockDropTarget, DockLayoutState, PaneLayoutPreset, PaneSlot};

fn run_fuzz_target(target: &str, body: impl FnMut(&mut Rng64, usize)) {
    fuzz::run_fuzz_target("-p zn-ui-tests --test fuzz_rust", target, body);
}

// =================================================================================================
// Shared helpers
// =================================================================================================

static FUZZ_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = FUZZ_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "zn-fuzz-{label}-{}-{seq}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create fuzz temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates")
        .parent()
        .expect("gpui-rs")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn read_cite_fixture(name: &str) -> String {
    let path = repo_root()
        .join("gpui-rs")
        .join("crates")
        .join("zn-cite-runtime")
        .join("tests")
        .join("fixtures")
        .join(name);
    fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read CSL fixture {}: {e}", path.display()))
}

fn build_minimal_valid_pdf() -> Vec<u8> {
    let content_stream = b"q\n0.1 0.2 0.4 rg\n72 700 400 24 re f\nQ\n";
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let o1 = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let o2 = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 3 0 R ] /Count 1 >>\nendobj\n");
    let o3 = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << >> >>\nendobj\n",
    );
    let o4 = pdf.len();
    pdf.extend_from_slice(
        format!("4 0 obj\n<< /Length {} >>\nstream\n", content_stream.len()).as_bytes(),
    );
    pdf.extend_from_slice(content_stream);
    pdf.extend_from_slice(b"endstream\nendobj\n");

    let xref = pdf.len();
    pdf.extend_from_slice(
        format!(
            "xref\n0 5\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n{o3:010} 00000 n \n{o4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

// =================================================================================================
// 1. Importers & Format Detection (`zn-io` via `zn-wasm-runtime::io_bridge`)
// =================================================================================================

#[test]
fn fuzz_importers_and_format_detection() {
    const FORMAT_SEEDS: &[&str] = &[
        // BibTeX
        "@article{patel2026,\n  author = {Patel, David and M\\\"{u}ller, Anna},\n  title = {{Diagnostic Accuracy} of Foundation Models},\n  journal = {The Lancet Digital Health},\n  year = {2026},\n  volume = {8},\n  pages = {e214--e228},\n  doi = {10.1016/S2589-7500(26)00042-1}\n}\n",
        // RIS
        "TY  - JOUR\nAU  - Patel, David\nAU  - Smith, Jane\nTI  - Enhanced recovery protocols\nJO  - NEJM\nPY  - 2026\nSP  - 812\nEP  - 826\nDO  - 10.1056/NEJMoa2511092\nER  - \n",
        // EndNote XML
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><xml><records><record><ref-type name=\"Journal Article\">17</ref-type><contributors><authors><author>Vance, Elena</author></authors></contributors><titles><title>EndNote XML Study</title><secondary-title>Nature Medicine</secondary-title></titles><dates><year>2025</year></dates></record></records></xml>",
        // MODS XML
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><modsCollection xmlns=\"http://www.loc.gov/mods/v3\"><mods><titleInfo><title>MODS Scholarly Record</title></titleInfo><name type=\"personal\"><namePart type=\"family\">Sobo</namePart><namePart type=\"given\">Nathan</namePart></name><originInfo><dateIssued>2025</dateIssued></originInfo></mods></modsCollection>",
        // PubMed / NBIB
        "PMID- 39991234\nOWN - NLM\nTI  - Prospective multicentre radiology calibration.\nFAU - Patel, David\nAU  - Patel D\nJT  - The Lancet Digital Health\nDP  - 2026 Apr\nPG  - e214-e228\nLID - 10.1016/S2589-7500(26)00042-1 [doi]\n",
        // Zotero RDF
        "<?xml version=\"1.0\"?><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:bib=\"http://purl.org/net/biblio#\"><bib:Article rdf:about=\"#item_1\"><dc:title>RDF Bibliographic Entry</dc:title><dc:date>2025</dc:date></bib:Article></rdf:RDF>",
        // CSL-JSON
        r#"[{"id":"csl1","type":"article-journal","title":"CSL-JSON Unicode الذكاء الاصطناعي","author":[{"family":"المنصور","given":"ليلى"}],"issued":{"date-parts":[[2025,6,10]]},"DOI":"10.5555/csl.2025"}]"#,
        // Zotero CSV
        "\"Key\",\"Item Type\",\"Publication Year\",\"Author\",\"Title\",\"Publication Title\",\"DOI\"\n\"CSV00001\",\"journalArticle\",\"2026\",\"Patel, David; Vance, Elena\",\"CSV Clinical Evaluation\",\"Lancet\",\"10.5555/csv.2026\"\n",
    ];
    const EXPORT_FORMATS: &[&str] = &[
        "bibtex", "biblatex", "ris", "csljson", "csv", "endnote", "mods", "rdf",
    ];

    run_fuzz_target("fuzz_importers_and_format_detection", |rng, case_idx| {
        let payload = if case_idx < FORMAT_SEEDS.len() {
            FORMAT_SEEDS[case_idx].to_owned()
        } else {
            match rng.gen_usize(5) {
                // Mutate one known format
                0 | 1 => {
                    let seed = *rng.choose(FORMAT_SEEDS);
                    rng.mutate_utf8(seed, 1024)
                }
                // Splice two formats together
                2 => {
                    let a = *rng.choose(FORMAT_SEEDS);
                    let b = *rng.choose(FORMAT_SEEDS);
                    let cut_a = rng.gen_usize(a.chars().count() + 1);
                    let cut_b = rng.gen_usize(b.chars().count() + 1);
                    let mut s: String = a.chars().take(cut_a).collect();
                    s.push('\n');
                    s.extend(b.chars().skip(cut_b));
                    s
                }
                // Deeply nested BibTeX braces / XML tags
                3 => {
                    let depth = rng.gen_range_usize(1, 40);
                    if rng.gen_bool() {
                        format!(
                            "@article{{k, title={}{}x{}{}}}",
                            "{".repeat(depth),
                            rng.gen_mixed_utf8(6),
                            "}".repeat(depth),
                            if rng.gen_bool() { "}" } else { "" }
                        )
                    } else {
                        format!(
                            "<xml>{}text{}</xml>",
                            "<a>".repeat(depth),
                            "</a>".repeat(depth / 2)
                        )
                    }
                }
                // Pure arbitrary UTF-8
                _ => rng.gen_mixed_utf8(48),
            }
        };

        if let Ok(items) = import_text_auto(&payload) {
            if !items.is_empty() {
                let sample = &items[..items.len().min(4)];
                let fmt = *rng.choose(EXPORT_FORMATS);
                let _ = export_items(sample, fmt);
            }
        }
    });
}

// =================================================================================================
// 2. Notes HTML <-> Markdown & XSS Sanitizer (`zn-notes`)
// =================================================================================================

#[test]
fn fuzz_notes_html_markdown_and_xss_sanitizer() {
    const HTML_SEEDS: &[&str] = &[
        "<div data-schema-version=\"9\"><h1>ملخص سريري</h1><p>Observed <strong>sensitivity</strong> &amp; H<sub>2</sub>O.</p></div>",
        "<table><thead><tr><th>A</th><th align=\"right\">B</th></tr></thead><tbody><tr><td>1</td><td align=\"right\">2</td></tr></tbody></table>",
        "<ul><li><input type=\"checkbox\" checked> Done<ul><li>Nested</li></ul></li></ul><pre><code class=\"language-rust\">fn f() {}</code></pre>",
        "<blockquote><p>Quote with <a href=\"https://example.org/?a=1&amp;b=2\">link</a> and <img src=\"data:image/png;base64,AAAA\" alt=\"fig\"></p></blockquote>",
    ];
    const XSS_TAGS: &[&str] = &[
        "<script>alert(1)</script>",
        "<ScRiPt src=\"https://evil.example/x.js\">evil()</ScRiPt>",
        "<script type=\"text/javascript\">document.cookie</script>",
        "<img src=x onerror=\"alert(1)\">",
        "<svg onload=\"alert(1)\"><script>alert(2)</script></svg>",
        "<a href=\"javascript:alert(1)\">click me</a>",
        "<a href=\"JaVaScRiPt:alert(2)\">case</a>",
        "<a href=\"java\tscript:alert(3)\">tab</a>",
        "<a href=\"java\nscript:alert(4)\">newline</a>",
        "<iframe src=\"javascript:alert(5)\"></iframe>",
        "<p onclick=\"alert(6)\" onmouseover=\"evil()\">event attr</p>",
        "<style>body{background:url(javascript:alert(7))}</style>",
    ];
    const BAD_SCHEMES: &[&str] = &[
        "javascript:alert(1)",
        "JAVASCRIPT:void(0)",
        "  java\tscript:alert(1)",
        "\u{0001}java\r\nscript:evil()",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "data:text/html,<script>alert(1)</script>",
    ];

    run_fuzz_target("fuzz_notes_html_markdown_and_xss_sanitizer", |rng, _| {
        // A. Arbitrary HTML & Markdown never panic
        let raw_html = if rng.gen_bool() {
            let seed = *rng.choose(HTML_SEEDS);
            rng.mutate_utf8(seed, 600)
        } else {
            rng.gen_mixed_utf8(40)
        };
        let md = html_to_markdown(&raw_html);
        let back_html = markdown_to_html(&md);
        let _ = note_plain_text_and_title(&raw_html);
        let _ = is_simple_note_html(&raw_html);
        let _ = decode_html_entities(&raw_html);
        let _ = escape_html_text(&raw_html);
        let _ = escape_html_attr(&raw_html);

        // Batch JSON API matches single-item conversions and never panics on invalid JSON
        let batch_in = json!([&raw_html, &back_html]).to_string();
        let batch_out = batch_html_to_markdown_json(&batch_in)
            .expect("batch_html_to_markdown_json must succeed on valid JSON array");
        let parsed_batch: Vec<String> = serde_json::from_str(&batch_out)
            .expect("batch_html_to_markdown_json must return a JSON string array");
        assert_eq!(
            parsed_batch.len(),
            2,
            "batch output length must match input array length"
        );
        assert_eq!(parsed_batch[0], md);
        assert_eq!(parsed_batch[1], html_to_markdown(&back_html));
        let _ = batch_html_to_markdown_json(&raw_html);

        // B. Structured XSS payloads: sanitized HTML output MUST strip `<script` and `javascript:`
        //    and event handler attributes (`onerror=`, `onload=`, `onclick=`).
        let safe_prefix = "Safe clinical note";
        let xss_a = *rng.choose(XSS_TAGS);
        let xss_b = *rng.choose(XSS_TAGS);
        let xss_html =
            format!("<div data-schema-version=\"9\"><p>{safe_prefix}</p>{xss_a}{xss_b}</div>");
        let sanitized_md = html_to_markdown(&xss_html);
        let sanitized_html = markdown_to_html(&sanitized_md);
        let lower = sanitized_html.to_ascii_lowercase();
        assert!(
            !lower.contains("<script"),
            "sanitized HTML leaked <script: {sanitized_html}"
        );
        assert!(
            !lower.contains("javascript:"),
            "sanitized HTML leaked javascript:: {sanitized_html}"
        );
        assert!(
            !lower.contains("onerror=")
                && !lower.contains("onload=")
                && !lower.contains("onclick="),
            "sanitized HTML leaked inline event handler: {sanitized_html}"
        );

        // C. Direct Markdown XSS payloads -> `markdown_to_html` escapes `<script` & strips `javascript:`
        let bad_url = *rng.choose(BAD_SCHEMES);
        let xss_md = format!(
            "# Heading\n\n<script>alert(1)</script>\n\n[Click]({bad_url}) and ![Img]({bad_url})\n"
        );
        let md_out = markdown_to_html(&xss_md);
        let md_lower = md_out.to_ascii_lowercase();
        assert!(
            !md_lower.contains("<script"),
            "markdown_to_html leaked unescaped <script: {md_out}"
        );
        assert!(
            !md_lower.contains("javascript:"),
            "markdown_to_html leaked javascript: URL: {md_out}"
        );

        // D. URL sanitizer rejects all dangerous schemes (including obfuscated control/whitespace)
        assert!(
            !is_safe_href(bad_url),
            "is_safe_href must reject dangerous URL: {bad_url:?}"
        );
        assert!(
            !is_safe_img_src(bad_url),
            "is_safe_img_src must reject dangerous URL: {bad_url:?}"
        );
        assert!(
            !is_safe_img_src("data:image/svg+xml,<svg onload=alert(1)>"),
            "is_safe_img_src must reject data:image/svg+xml"
        );
    });
}

// =================================================================================================
// 3. Better BibTeX Formula Parser & Citekey Generator (`zn-bbt` via `zn-cite-runtime`)
// =================================================================================================

#[test]
fn fuzz_bbt_formula_parser_and_citekey_gen() {
    const FORMULA_SEEDS: &[&str] = &[
        "auth.lower + shorttitle(3,3) + year",
        "auth(0,1) + veryshorttitle + year",
        "auth.fold.lower + year + shorttitle(1,2).lower",
        "authors(2,1).lower + '_' + year",
        "[auth:lower][year][shorttitle3_3]",
        "zotero.clean + year",
        "auth.lower + ':' + year + ':' + title.skipwords.select(1,2)",
        "auth.lower || editors.lower || 'anon' + year",
        "len(title) + year + auth.capitalize",
    ];

    run_fuzz_target(
        "fuzz_bbt_formula_parser_and_citekey_gen",
        |rng, case_idx| {
            let formula = if case_idx < FORMULA_SEEDS.len() {
                FORMULA_SEEDS[case_idx].to_owned()
            } else if rng.gen_bool() {
                let seed = *rng.choose(FORMULA_SEEDS);
                rng.mutate_utf8(seed, 180)
            } else {
                rng.gen_mixed_utf8(28)
            };

            let creator_count = rng.gen_usize(5);
            let mut creators = Vec::with_capacity(creator_count);
            for _ in 0..creator_count {
                if rng.gen_bool() {
                    creators.push(json!({
                        "creatorType": "author",
                        "firstName": rng.gen_mixed_utf8(4),
                        "lastName": rng.gen_mixed_utf8(5)
                    }));
                } else {
                    creators.push(json!({
                        "creatorType": "author",
                        "name": rng.gen_mixed_utf8(6)
                    }));
                }
            }

            let extra = if rng.gen_usize(4) == 0 {
                format!("Citation Key: {}", rng.gen_mixed_utf8(5))
            } else {
                rng.gen_mixed_utf8(6)
            };

            let item = json!({
                "key": format!("BBT{:05}", case_idx % 99_999),
                "itemType": *rng.choose(&["journalArticle", "book", "conferencePaper", "report", "preprint", ""]),
                "title": rng.gen_mixed_utf8(12),
                "creators": creators,
                "date": *rng.choose(&["2026-04-12", "Spring 2020", "c. 1890", "", "????", "2025/2026", "١٤٤٧"]),
                "publicationTitle": rng.gen_mixed_utf8(8),
                "DOI": rng.gen_mixed_utf8(6),
                "language": *rng.choose(&["en", "ar", "he", "fa", "zh", "de", ""]),
                "extra": extra
            });

            let key_custom = generate_bbt_citekey(&item, Some(&formula));
            assert!(
                !key_custom.is_empty(),
                "generate_bbt_citekey with custom formula must return non-empty key"
            );
            let key_default = generate_bbt_citekey(&item, None);
            assert!(
                !key_default.is_empty(),
                "generate_bbt_citekey with default formula must return non-empty key"
            );
        },
    );
}

// Relational properties: two functions that must agree, or an input that must never panic. The
// target above only checks "non-empty key", so it cannot see a validator and a formatter disagreeing.
#[test]
fn fuzz_bbt_postfix_template_validator_matches_formatter() {
    use zn_bbt::formula::{format_postfix, valid_postfix};
    const PIECES: &[&str] = &[
        "%(a)s", "%(A)s", "%(n)s", "%(n)3d", "%(n)03d", "%(a)3d", "%(A)03d", "%(x)s", "%(n)d", "%(n)",
        "%", "(", ")", "a", "s", "d", "3", "0", "-", "_", " ", "é", "漢",
    ];
    const INDICES: &[f64] = &[
        0.0, 1.0, 2.0, 25.0, 26.0, 27.0, 701.0, 702.0, 9_007_199_254_740_991.0, -1.0, f64::NAN,
        f64::INFINITY, f64::NEG_INFINITY, 1e300,
    ];

    run_fuzz_target("fuzz_bbt_postfix_template_validator_matches_formatter", |rng, _| {
        let mut t = String::new();
        for _ in 0..rng.gen_range_usize(1, 6) {
            if rng.gen_usize(5) == 0 {
                t.push_str(&rng.gen_mixed_utf8(3));
            } else {
                t.push_str(rng.choose(PIECES));
            }
        }
        // Never panics, whatever the template and index.
        for &i in INDICES {
            let _ = format_postfix(&t, i);
        }
        // A template the validator accepts must give different text to different duplicates,
        // otherwise two items share one citation key.
        if valid_postfix(&t) {
            let mut seen = HashSet::new();
            for i in 0..60 {
                assert!(
                    seen.insert(format_postfix(&t, f64::from(i))),
                    "valid_postfix({t:?}) accepted but format_postfix repeats text at index {i}"
                );
            }
        }
    });
}

#[test]
fn fuzz_bbt_postfix_start_argument_never_panics() {
    run_fuzz_target("fuzz_bbt_postfix_start_argument_never_panics", |rng, case_idx| {
        // The 2nd argument of postfix()/infix() is user-typed: long runs of letters overflowed an isize.
        let len = if case_idx % 4 == 0 { rng.gen_range_usize(10, 40) } else { rng.gen_usize(12) };
        let letters: String = (0..len)
            .map(|_| char::from(if rng.gen_bool() { b'a' } else { b'A' } + (rng.gen_u8() % 26)))
            .collect();
        let formula = format!("auth.lower + postfix('%(a)s', '{letters}') + year");
        let item = json!({
            "key": "K", "itemType": "book", "date": "2000",
            "creators": [{ "creatorType": "author", "lastName": "Li" }]
        });
        assert!(!generate_bbt_citekey(&item, Some(&formula)).is_empty());
    });
}

#[test]
fn fuzz_bbt_extra_citation_key_parse_and_strip_agree() {
    use zn_bbt::text::{parse_extra, strip_citation_key_line};
    const LABELS: &[&str] = &["Citation Key", "Citation-Key", "citation key", "CITATION-KEY", "Citation - Key", "CitationKey", "Citation  Key"];
    run_fuzz_target("fuzz_bbt_extra_citation_key_parse_and_strip_agree", |rng, _| {
        let mut lines: Vec<String> = Vec::new();
        for _ in 0..rng.gen_range_usize(1, 5) {
            match rng.gen_usize(3) {
                0 => lines.push(format!("{}{}: {}", " ".repeat(rng.gen_usize(3)), rng.choose(LABELS), rng.gen_mixed_utf8(3))),
                1 => lines.push(format!("DOI: 10.{}/x", rng.gen_usize(9999))),
                _ => lines.push(rng.gen_mixed_utf8(6)),
            }
        }
        let extra = lines.join(if rng.gen_bool() { "\n" } else { "\r\n" });
        let stripped = strip_citation_key_line(&extra);
        // Whatever parse_extra reads as the key, strip must remove: nothing may remain to be read again.
        assert!(
            parse_extra(Some(&stripped)).citation_key.is_empty(),
            "strip_citation_key_line left a readable key.\n extra={extra:?}\n stripped={stripped:?}"
        );
        assert_eq!(strip_citation_key_line(&stripped), stripped, "strip must be idempotent: {extra:?}");
    });
}

#[test]
fn fuzz_zinc_links_from_other_programs() {
    use zn_ui_state::backend::zinc_link::{parse_zinc_link, LinkItem};
    use zn_ui_state::LibraryView;
    const KEYS: &[u8] = b"23456789ABCDEFGHIJKLMNPQRSTUVWXYZ";
    let is_key = |key: &str| !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric());
    run_fuzz_target("fuzz_zinc_links_from_other_programs", |rng, _| {
        let mut key = || -> String { (0..8).map(|_| char::from(KEYS[rng.gen_usize(KEYS.len())])).collect() };
        let (item, view_key) = (key(), key());
        let annotation = format!("a{}", rng.gen_mixed_utf8(3));
        let group = rng.gen_bool().then(|| i64::try_from(rng.gen_usize(9_999_999)).unwrap());
        let citation_key = rng.gen_bool().then(|| format!("k{}", rng.gen_mixed_utf8(3)));
        let open = rng.gen_bool();
        let page = rng.gen_range_usize(1, 5_000);
        let library = match group {
            Some(group) => format!("groups/{group}/"),
            None => (*rng.choose(&["library/", ""])).to_owned(),
        };
        let place = match &citation_key {
            Some(key) => format!("@{}", key.bytes().map(|b| format!("%{b:02X}")).collect::<String>()),
            None => item.clone(),
        };
        let (within, view) = match rng.gen_usize(3) {
            0 => (String::new(), None),
            1 => (format!("collections/{view_key}/"), Some(LibraryView::Collection(view_key))),
            _ => (format!("searches/{view_key}/"), Some(LibraryView::SavedSearch(view_key))),
        };
        let link = format!(
            "zinc://{}/{library}{within}items/{place}?page={page}&annotation={}",
            if open { *rng.choose(&["open-file", "open-pdf"]) } else { "select" },
            zn_doc_cite::universal_cite::percent_encode_component(&annotation)
        );

        // A link that is written correctly is read back exactly.
        let read = parse_zinc_link(&link).unwrap_or_else(|| panic!("refused {link}"));
        let wanted = match citation_key {
            Some(key) => LinkItem::CitationKey(key),
            None => LinkItem::Key(item),
        };
        assert_eq!(read.group, group, "{link}");
        assert_eq!(read.view, view, "{link}");
        assert_eq!(read.item, Some(wanted), "{link}");
        assert_eq!(read.open, open, "{link}");
        assert_eq!(read.page, open.then_some(page), "{link}");
        assert_eq!(read.annotation, open.then_some(annotation), "{link}");

        // A broken one is refused, or gives nothing but plain keys and pages from 1.
        let broken = rng.mutate_utf8(&link, 120);
        if let Some(read) = parse_zinc_link(&broken) {
            match &read.item {
                Some(LinkItem::Key(key)) => assert!(is_key(key), "{broken:?}"),
                Some(LinkItem::CitationKey(key)) => assert!(!key.is_empty(), "{broken:?}"),
                None => assert!(read.view.is_some() && !read.open, "{broken:?}"),
            }
            if let Some(LibraryView::Collection(key) | LibraryView::SavedSearch(key)) = &read.view {
                assert!(is_key(key), "{broken:?}");
            }
            assert_ne!(read.page, Some(0), "{broken:?}");
            assert!(read.annotation.as_deref().is_none_or(|key| !key.is_empty()), "{broken:?}");
        }
    });
}

#[test]
fn fuzz_live_messages_of_zotero_org_never_panic() {
    use zn_http_fetch::live_updates::{LiveNews, news_in};
    run_fuzz_target("fuzz_live_messages_of_zotero_org_never_panic", |rng, _| {
        let version = rng.next_u64() as i64;
        let topic = format!("/{}/{}", rng.choose(&["users", "groups", ""]), rng.next_u64());
        let message = format!(r#"{{"event":"topicUpdated","topic":"{topic}","version":{version}}}"#);
        assert_eq!(news_in(&message), Some(LiveNews::Changed { topic, version }));
        let _ = news_in(&rng.mutate_utf8(&message, 200));
    });
}

#[test]
fn fuzz_sync_http_date_parser_stays_in_range() {
    use zn_sync::websync::client::parse_http_or_iso_date_ms;
    const MONTHS: &[&str] = &["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    // The HTTP-date branch is limited to years 0..=9999; the ISO branch reads 4 characters, so "-999".."9999".
    const MIN_MS: i64 = -100_000_000_000_000;
    const MAX_MS: i64 = 260_000_000_000_000;

    run_fuzz_target("fuzz_sync_http_date_parser_stays_in_range", |rng, case_idx| {
        let year = match rng.gen_usize(6) {
            0 => format!("{}", rng.next_u64()),
            1 => format!("{}", rng.next_u64() as i64),
            2 => format!("-{}", rng.gen_usize(100_000)),
            3 => "9223372036854775807".to_owned(),
            _ => format!("{:04}", rng.gen_usize(10_000)),
        };
        let date = if case_idx % 3 == 0 {
            format!("{year}-{:02}-{:02}T{:02}:{:02}:{:02}Z", rng.gen_usize(13), rng.gen_usize(32), rng.gen_usize(25), rng.gen_usize(61), rng.gen_usize(61))
        } else {
            format!(
                "Sun, {:02} {} {year} {:02}:{:02}:{:02} GMT",
                rng.gen_range_usize(1, 31),
                rng.choose(MONTHS),
                rng.gen_usize(24),
                rng.gen_usize(60),
                rng.gen_usize(61)
            )
        };
        let date = if rng.gen_usize(4) == 0 { rng.mutate_utf8(&date, 60) } else { date };
        if let Some(ms) = parse_http_or_iso_date_ms(&date) {
            assert!((MIN_MS..=MAX_MS).contains(&ms), "{date:?} parsed to out-of-range {ms}");
        }
    });
}

/// A WebDAV server that gives the same answer to every request and keeps what is written.
struct FixedWebDav {
    status: u16,
    body: Vec<u8>,
    written: std::sync::Mutex<HashMap<String, Vec<u8>>>,
}

impl FixedWebDav {
    fn new(status: u16, body: Vec<u8>) -> Self {
        Self { status, body, written: Default::default() }
    }
}

impl HttpBackend for FixedWebDav {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let (status, body) = if req.method == "PUT" {
            let name = req.url.rsplit('/').next().unwrap_or_default().to_owned();
            self.written.lock().unwrap().insert(name, req.body.unwrap_or_default());
            (201, Vec::new())
        } else if req.method == "DELETE" {
            (204, Vec::new())
        } else {
            (self.status, self.body.clone())
        };
        Ok(HttpResponse { status, headers: Default::default(), body })
    }
}

fn is_attachment_key(key: &str) -> bool {
    key.len() == 8 && key.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// The folder listing finds exactly the attachments with both files, however the server writes its
/// XML, and never reports a key that the answer does not contain.
#[test]
fn fuzz_webdav_folder_listing() {
    const KEY_CHARS: &[u8] = b"23456789ABCDEFGHIJKLMNPQRSTUVWXYZ";
    const FOLDERS: &[&str] =
        &["/zotero/", "/remote.php/dav/files/ada/zotero/", "https://dav.example.org/a%20b/zotero/", "/ABCD2345/zotero/"];
    let storage = WebDavStorage::new("https://dav.example.org", "ada", "s3cret").unwrap();

    run_fuzz_target("fuzz_webdav_folder_listing", |rng, _| {
        let prefix = *rng.choose(&["", "d:", "D:", "lp1:"]);
        let folder = *rng.choose(FOLDERS);
        let space = *rng.choose(&["", "\n", "\r\n  "]);
        let href_space = *rng.choose(&["", " ", "\t", "\n", "\r\n  "]);
        let mut complete = HashSet::new();
        let mut names = vec![String::new()];
        for _ in 0..rng.gen_usize(12) {
            let key: String = (0..8).map(|_| char::from(*rng.choose(KEY_CHARS))).collect();
            let (zip, prop) = (rng.gen_bool(), rng.gen_bool());
            if zip {
                names.push(format!("{key}.zip"));
            }
            if prop {
                names.push(format!("{key}.prop"));
            }
            // Names that only look like an attachment.
            match rng.gen_usize(5) {
                0 => names.push(format!("{}.zip", key.to_lowercase())),
                1 => names.push(format!("{key}.zip.part")),
                2 => names.push(format!("X{key}.prop")),
                _ => {}
            }
            if zip && prop {
                complete.insert(key);
            }
        }
        // The order of the files is up to the server.
        for i in (1..names.len()).rev() {
            names.swap(i, rng.gen_usize(i + 1));
        }
        let mut xml = format!("<?xml version=\"1.0\"?>{space}<{prefix}multistatus>{space}");
        for name in &names {
            xml.push_str(&format!(
                "<{prefix}response>{space}<{prefix}href>{href_space}{folder}{name}{href_space}</{prefix}href>{space}\
                 <{prefix}propstat><{prefix}status>HTTP/1.1 200 OK</{prefix}status></{prefix}propstat>{space}\
                 </{prefix}response>{space}"
            ));
        }
        xml.push_str(&format!("</{prefix}multistatus>"));
        let found = storage.stored_keys(&FixedWebDav::new(207, xml.clone().into_bytes())).unwrap();
        assert_eq!(found, complete, "{xml}");

        let broken = if rng.gen_bool() {
            rng.mutate_bytes(xml.as_bytes(), xml.len() + 64)
        } else {
            rng.gen_bytes(400)
        };
        let contains = |part: String| {
            let pat = part.as_bytes();
            broken.windows(pat.len()).enumerate().any(|(i, w)| {
                if w != pat {
                    return false;
                }
                let rest = &broken[i + pat.len()..];
                rest.iter()
                    .find(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                    .is_some_and(|b| *b == b'<')
            })
        };
        for key in storage.stored_keys(&FixedWebDav::new(207, broken.clone())).unwrap() {
            assert!(is_attachment_key(&key), "{key:?} is not a key");
            assert!(contains(format!("/{key}.zip")) && contains(format!("/{key}.prop")), "{key}");
        }
    });
}

/// A `.prop` file reads back as it was written, and a damaged one gives usable values or none.
#[test]
fn fuzz_webdav_prop_file() {
    // The largest time that a `.prop` file can hold: 13 digits of milliseconds.
    const MAX_MTIME: u64 = 9_999_999_999_999;
    let storage = WebDavStorage::new("https://dav.example.org", "ada", "s3cret").unwrap();

    run_fuzz_target("fuzz_webdav_prop_file", |rng, _| {
        let md5_lower = format!("{:016x}{:016x}", rng.next_u64(), rng.next_u64());
        let upper = rng.gen_bool();
        let written = FileProperties {
            mtime: (rng.next_u64() % (MAX_MTIME + 1)) as i64,
            md5: rng.gen_bool().then(|| {
                if upper {
                    md5_lower.to_ascii_uppercase()
                } else {
                    md5_lower.clone()
                }
            }),
        };
        let expected = FileProperties {
            mtime: written.mtime,
            md5: written.md5.as_deref().map(str::to_ascii_lowercase),
        };
        let server = FixedWebDav::new(404, Vec::new());
        storage.upload(&server, "ABCD2345", b"zip".to_vec(), &written).unwrap();
        let prop = server.written.lock().unwrap()["ABCD2345.prop"].clone();
        let read = |body: Vec<u8>| {
            storage.properties(&FixedWebDav::new(200, body), "ABCD2345").unwrap()
        };
        assert_eq!(read(prop.clone()), Some(expected));

        let broken = match rng.gen_usize(4) {
            0 => rng.gen_bytes(200),
            1 => rng.gen_mixed_utf8(30).into_bytes(),
            // Very old versions of Zotero wrote only the time, in seconds.
            2 => rng.mutate_bytes(b"1798357024", 40),
            _ => rng.mutate_bytes(&prop, 300),
        };
        let shown = String::from_utf8_lossy(&broken).into_owned();
        if let Some(found) = read(broken) {
            assert!((0..=MAX_MTIME as i64).contains(&found.mtime), "{shown:?}: {found:?}");
            if let Some(md5) = &found.md5 {
                assert!(
                    md5.len() == 32 && md5.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                    "{shown:?}: {found:?}"
                );
            }
        }
    });
}

// =================================================================================================
// 4. Bidi & UTF-8 Safe Truncation (`zn-ui-theme::bidi`)
// =================================================================================================

#[test]
fn fuzz_bidi_and_utf8_truncation() {
    const LANGUAGES: &[&str] = &[
        "",
        "en",
        "en-US",
        "ar",
        "ar-EG",
        "he",
        "he-IL",
        "fa",
        "fa-IR",
        "ur",
        "yi",
        "ps",
        "sd",
        "ug",
        "ckb",
        "syr",
        "العربية",
        "עברית",
        "فارسی",
        "zh-Hans",
        "sr-Arab",
        "az-Arab-IR",
        "invalid_lang_tag_123",
    ];
    const LTR_ID_FIELDS: &[&str] = &["DOI", "ISBN", "ISSN", "url", "citationKey", "dateAdded"];
    const TEXT_FIELDS: &[&str] = &["title", "abstractNote", "publicationTitle", "publisher"];

    run_fuzz_target("fuzz_bidi_and_utf8_truncation", |rng, _| {
        let text = rng.gen_mixed_utf8(40);
        let char_count = text.chars().count();

        // Strong char classification consistency
        for ch in text.chars() {
            assert!(
                !(is_rtl_char(ch) && is_ltr_char(ch)),
                "char {ch:?} cannot be both strong RTL and strong LTR"
            );
        }

        // `is_rtl` and `base_dir` agreement
        let rtl = is_rtl(&text);
        assert_eq!(rtl, base_dir(&text, Dir::Ltr) == Dir::Rtl);

        // `auto_bidi` invariants
        let isolated = auto_bidi(&text);
        if rtl {
            assert!(
                isolated.starts_with('\u{2067}') && isolated.ends_with('\u{2069}'),
                "RTL text must be wrapped with RLI..PDI: {isolated:?}"
            );
            assert!(isolated.contains(&text));
        } else {
            assert_eq!(isolated, text);
        }

        // `bidi_isolate` invariants
        let iso_ltr = bidi_isolate(&text, Dir::Ltr);
        let iso_rtl = bidi_isolate(&text, Dir::Rtl);
        if text.is_empty() {
            assert!(iso_ltr.is_empty() && iso_rtl.is_empty());
        } else {
            assert!(iso_ltr.starts_with('\u{2066}') && iso_ltr.ends_with('\u{2069}'));
            assert!(iso_rtl.starts_with('\u{2067}') && iso_rtl.ends_with('\u{2069}'));
        }

        // `safe_truncate_chars` invariants across boundary lengths
        let max_chars = rng.gen_usize(char_count + 6);
        let trunc = safe_truncate_chars(&text, max_chars);
        if max_chars == 0 {
            assert!(trunc.is_empty());
        } else if char_count <= max_chars {
            assert_eq!(trunc, text);
        } else {
            assert!(
                trunc.ends_with('…'),
                "truncated string must end with ellipsis: {trunc:?}"
            );
            assert!(
                trunc.chars().count() <= max_chars + 1,
                "truncated char count {} exceeded max_chars+1 ({})",
                trunc.chars().count(),
                max_chars + 1
            );
        }

        // Field direction & block direction/alignment invariants
        let lang = *rng.choose(LANGUAGES);
        let _ = language_to_iso6391(lang);
        let _ = is_rtl_language(lang);

        let ltr_field = *rng.choose(LTR_ID_FIELDS);
        assert_eq!(
            field_direction(ltr_field, None, Some(lang)),
            FieldDir::Ltr,
            "identifier/date field {ltr_field} must stay LTR even for language {lang:?}"
        );

        let txt_field = *rng.choose(TEXT_FIELDS);
        let fd = field_direction(
            txt_field,
            None,
            if lang.is_empty() { None } else { Some(lang) },
        );
        let _ = fd.resolve(&text);

        let dir_attr = *rng.choose(&[None, Some("rtl"), Some("ltr"), Some("auto"), Some("RTL")]);
        let resolved_dir = block_dir(dir_attr, &text);
        let align_attr =
            *rng.choose(&[None, Some("left"), Some("right"), Some("center"), Some("")]);
        let _ = block_align(align_attr, resolved_dir);
    });
}

// =================================================================================================
// 5. Layout Editor State Machine & Responsive Panes (`zn-gpui-app::layout_editor` + responsive math)
// =================================================================================================

#[derive(Debug, Clone, Copy, PartialEq)]
struct ResponsivePanes {
    left_open: bool,
    right_open: bool,
    sidebar_w: f32,
    inspector_w: f32,
    center_min_w: f32,
}

/// Pure responsive pane-clamping model matching `zn-gpui-app/src/app.rs`
/// (`compute_responsive_library_panes_with_override`).
fn compute_responsive_panes(
    viewport_w: f32,
    left_open: bool,
    right_open: bool,
    sidebar_w: f32,
    inspector_w: f32,
    narrow_override: Option<PaneSlot>,
) -> ResponsivePanes {
    const DESKTOP_FULL_W: f32 = 1050.0;
    const NARROW_COLLAPSE_W: f32 = 760.0;
    const MIN_CENTER_W: f32 = 460.0;
    const MIN_SIDEBAR_W: f32 = 170.0;
    const MIN_INSPECTOR_W: f32 = 240.0;
    const NARROW_MAX_SIDE_W: f32 = 220.0;
    const NARROW_SIDE_RATIO: f32 = 0.36;
    const CHROME_OVERHEAD_3COL: f32 = 36.0;
    const CHROME_OVERHEAD_2COL: f32 = 24.0;

    if !viewport_w.is_finite() || viewport_w <= 0.0 || viewport_w >= DESKTOP_FULL_W {
        return ResponsivePanes {
            left_open,
            right_open,
            sidebar_w,
            inspector_w,
            center_min_w: 320.0,
        };
    }

    if viewport_w < NARROW_COLLAPSE_W {
        let max_side_w = (viewport_w * NARROW_SIDE_RATIO).min(NARROW_MAX_SIDE_W);
        let (eff_left, eff_right, eff_sw, eff_iw) = match narrow_override {
            Some(PaneSlot::Sidebar) => {
                (true, false, sidebar_w.min(max_side_w).max(0.0), inspector_w)
            }
            Some(PaneSlot::Inspector) => {
                (false, true, sidebar_w, inspector_w.min(max_side_w).max(0.0))
            }
            _ => (false, false, sidebar_w, inspector_w),
        };
        let center_min_w = if eff_left {
            ((viewport_w - CHROME_OVERHEAD_2COL - eff_sw).max(160.0)).min(280.0)
        } else if eff_right {
            ((viewport_w - CHROME_OVERHEAD_2COL - eff_iw).max(160.0)).min(280.0)
        } else {
            (viewport_w - 24.0).clamp(180.0, 280.0)
        };
        return ResponsivePanes {
            left_open: eff_left,
            right_open: eff_right,
            sidebar_w: eff_sw,
            inspector_w: eff_iw,
            center_min_w,
        };
    }

    let mut eff_left = left_open;
    let mut eff_right = right_open;
    let mut eff_sw = sidebar_w;
    let mut eff_iw = inspector_w;

    if eff_left && eff_right {
        let avail_for_sides = (viewport_w - CHROME_OVERHEAD_3COL - MIN_CENTER_W).max(0.0);
        if eff_sw + eff_iw > avail_for_sides {
            if avail_for_sides >= MIN_SIDEBAR_W + MIN_INSPECTOR_W {
                let total = (eff_sw + eff_iw).max(1.0);
                let ratio = avail_for_sides / total;
                eff_sw = (eff_sw * ratio).max(MIN_SIDEBAR_W);
                eff_iw = (avail_for_sides - eff_sw).max(MIN_INSPECTOR_W);
                eff_sw = (avail_for_sides - eff_iw).max(MIN_SIDEBAR_W);
            } else {
                eff_right = false;
            }
        }
    }

    if eff_left && !eff_right {
        let avail_for_left = (viewport_w - CHROME_OVERHEAD_2COL - MIN_CENTER_W).max(0.0);
        if avail_for_left < MIN_SIDEBAR_W {
            eff_left = false;
        } else if eff_sw > avail_for_left {
            eff_sw = avail_for_left.max(MIN_SIDEBAR_W);
        }
    } else if !eff_left && eff_right {
        let avail_for_right = (viewport_w - CHROME_OVERHEAD_2COL - MIN_CENTER_W).max(0.0);
        if avail_for_right < MIN_INSPECTOR_W {
            eff_right = false;
        } else if eff_iw > avail_for_right {
            eff_iw = avail_for_right.max(MIN_INSPECTOR_W);
        }
    }

    let center_min_w = 280.0_f32.min((viewport_w - 24.0).max(180.0));
    ResponsivePanes {
        left_open: eff_left,
        right_open: eff_right,
        sidebar_w: eff_sw,
        inspector_w: eff_iw,
        center_min_w,
    }
}

fn assert_dock_layout_invariants(dock: &DockLayoutState) {
    assert!(!dock.columns.is_empty(), "layout must have >= 1 column");
    let mut seen = HashSet::new();
    for col in &dock.columns {
        assert!(!col.is_empty(), "every column must have >= 1 stack");
        for stack in col {
            assert!(!stack.panes.is_empty(), "every stack must have >= 1 pane");
            assert!(
                stack.panes.contains(&stack.active),
                "stack active {:?} not in {:?}",
                stack.active,
                stack.panes
            );
            for &slot in &stack.panes {
                assert!(
                    seen.insert(slot),
                    "duplicate pane slot {:?} in layout {:?}",
                    slot,
                    dock.columns
                );
            }
        }
    }
    for required in PaneSlot::DEFAULT_ORDER {
        assert!(
            seen.contains(&required),
            "pane slot {:?} vanished from layout {:?}",
            required,
            dock.columns
        );
        assert!(dock.locate(required).is_some());
    }
    assert_eq!(dock.flat_order().len(), 3);
    let json_text = dock.to_json();
    let roundtrip = DockLayoutState::from_json(&json_text)
        .expect("serialized DockLayoutState JSON must always round-trip");
    assert_eq!(roundtrip, dock.columns);
}

#[test]
fn fuzz_layout_editor_and_responsive_panes() {
    run_fuzz_target("fuzz_layout_editor_and_responsive_panes", |rng, _| {
        let mut dock = DockLayoutState::new_in_memory();
        let steps = rng.gen_range_usize(12, 40);

        for _ in 0..steps {
            let slot_a = *rng.choose(&PaneSlot::DEFAULT_ORDER);
            let slot_b = *rng.choose(&PaneSlot::DEFAULT_ORDER);
            let col = rng.gen_usize(dock.columns.len() + 2);
            let stack = if col < dock.columns.len() {
                rng.gen_usize(dock.columns[col].len() + 1)
            } else {
                0
            };

            match rng.gen_usize(11) {
                // swap_slots
                0 => {
                    let _ = dock.swap_slots(slot_a, slot_b);
                }
                // move_slot left
                1 => {
                    let _ = dock.move_left(slot_a);
                }
                // move_slot right
                2 => {
                    let _ = dock.move_right(slot_a);
                }
                // stack_on (tab stacking)
                3 => {
                    let _ = dock.apply_drop(slot_a, DockDropTarget::StackTab { col, stack });
                }
                // detach_tab / move to own column before or after
                4 => {
                    let target = if rng.gen_bool() {
                        DockDropTarget::BeforeColumn(col)
                    } else {
                        DockDropTarget::AfterColumn(col)
                    };
                    let _ = dock.apply_drop(slot_a, target);
                }
                // vertical split above/below (also detaches tabs)
                5 => {
                    let target = if rng.gen_bool() {
                        DockDropTarget::SplitAbove { col, stack }
                    } else {
                        DockDropTarget::SplitBelow { col, stack }
                    };
                    let _ = dock.apply_drop(slot_a, target);
                }
                // activate tab
                6 => {
                    let _ = dock.activate_stack_tab(col, stack, slot_a);
                }
                // undo
                7 => {
                    let _ = dock.undo();
                }
                // reset
                8 => {
                    let _ = dock.reset();
                }
                // preset
                9 => {
                    let preset = *rng.choose(PaneLayoutPreset::ALL);
                    let _ = dock.apply_preset(preset);
                }
                // arbitrary mutated JSON deserialization
                _ => {
                    let garbage = rng.mutate_utf8(&dock.to_json(), 512);
                    if let Some(parsed) = DockLayoutState::from_json(&garbage) {
                        // Any accepted JSON must still preserve all 3 slots uniquely.
                        let mut slots = HashSet::new();
                        for c in &parsed {
                            assert!(!c.is_empty());
                            for st in c {
                                assert!(!st.panes.is_empty());
                                assert!(st.panes.contains(&st.active));
                                for &s in &st.panes {
                                    assert!(slots.insert(s));
                                }
                            }
                        }
                        assert_eq!(slots.len(), 3);
                    }
                }
            }

            assert_dock_layout_invariants(&dock);
        }

        // Responsive viewport widths `200..=3000` (plus boundary edge values)
        let viewport_w = match rng.gen_usize(12) {
            0 => 0.0,
            1 => -50.0,
            2 => f32::NAN,
            3 => f32::INFINITY,
            _ => rng.gen_range_usize(200, 3000) as f32,
        };
        let left_open = rng.gen_bool();
        let right_open = rng.gen_bool();
        let sidebar_w = rng.gen_range_usize(140, 520) as f32;
        let inspector_w = rng.gen_range_usize(180, 640) as f32;
        let narrow_override = *rng.choose(&[
            None,
            Some(PaneSlot::Sidebar),
            Some(PaneSlot::Inspector),
            Some(PaneSlot::ItemList),
        ]);

        let eff = compute_responsive_panes(
            viewport_w,
            left_open,
            right_open,
            sidebar_w,
            inspector_w,
            narrow_override,
        );
        assert!(eff.sidebar_w.is_finite() && eff.sidebar_w >= 0.0);
        assert!(eff.inspector_w.is_finite() && eff.inspector_w >= 0.0);
        assert!(eff.center_min_w.is_finite() && eff.center_min_w >= 160.0);
        assert!(DockLayoutState::is_slot_visible(
            PaneSlot::ItemList,
            eff.left_open,
            eff.right_open
        ));

        if viewport_w.is_finite() && viewport_w > 0.0 && viewport_w < 760.0 {
            assert!(
                !(eff.left_open && eff.right_open),
                "narrow viewport {viewport_w}px must never open both sidebars simultaneously"
            );
            if narrow_override.is_none() || narrow_override == Some(PaneSlot::ItemList) {
                assert!(!eff.left_open && !eff.right_open);
            }
        } else if viewport_w.is_finite() && (760.0..1050.0).contains(&viewport_w) {
            let used_sides = (if eff.left_open { eff.sidebar_w } else { 0.0 })
                + (if eff.right_open { eff.inspector_w } else { 0.0 });
            let chrome = if eff.left_open && eff.right_open {
                36.0
            } else if eff.left_open || eff.right_open {
                24.0
            } else {
                0.0
            };
            if eff.left_open || eff.right_open {
                assert!(
                    viewport_w - used_sides - chrome >= 459.0,
                    "medium viewport {viewport_w}px crushed center pane: left={}({}), right={}({})",
                    eff.left_open,
                    eff.sidebar_w,
                    eff.right_open,
                    eff.inspector_w
                );
            }
        } else {
            assert_eq!(eff.left_open, left_open);
            assert_eq!(eff.right_open, right_open);
        }

        // Active visible pane inside every stack must remain consistent
        for col in &dock.columns {
            for stack in col {
                let vis = stack.visible_panes(eff.left_open, eff.right_open);
                let act = stack.active_visible(eff.left_open, eff.right_open);
                assert_eq!(vis.is_empty(), act.is_none());
            }
        }
    });
}

// =================================================================================================
// 6. Plugin ZIP, Manifest & Permissions / Net-Host Enforcement (`zn-wasm-runtime` + `zn-plugin-sup`)
// =================================================================================================

#[test]
fn fuzz_plugin_zip_manifest_and_permissions() {
    const MINIMAL_VALID_WASM: &[u8] = b"\x00asm\x01\x00\x00\x00";
    const ZIP_SLIP_NAMES: &[&str] = &[
        "../escape.txt",
        "../../outside/evil.wasm",
        "pkg/../../escape.json",
        "/etc/passwd",
        "C:\\Windows\\Temp\\escape.txt",
        "..\\..\\escape.wasm",
        "pkg/..\\..\\escape.txt",
        "manifest.json\0.txt",
    ];
    const FORBIDDEN_ZINC_URLS: &[&str] = &[
        "http://127.0.0.1:23119/connector/ping",
        "http://127.0.0.1:23120/api/items",
        "https://127.0.0.1:23119/connector/saveItems",
        "https://127.0.0.1:23120/api/library",
        "http://localhost:23119/connector/ping",
        "http://localhost:23120/api/cite/format",
        "http://[::1]:23119/connector/ping",
        "http://[::1]:23120/api/items",
        "http://LOCALHOST:23119/",
        "http://127.0.0.2:23119/connector/ping",
        "http://127.0.0.1:23120/mcp",
    ];

    let tmp = TempDirGuard::new("plugin-host");
    let plugins_dir = tmp.path().join("plugins");
    let cache_dir = tmp.path().join("cache");
    let state_file = plugins_dir.join("state.json");
    let staging_dir = tmp.path().join("staging");
    fs::create_dir_all(&plugins_dir).expect("plugins dir");
    fs::create_dir_all(&cache_dir).expect("cache dir");
    fs::create_dir_all(&staging_dir).expect("staging dir");

    let mut host = PluginHostRuntime::discover_with_options(
        &[(plugins_dir.clone(), false)],
        cache_dir,
        Some(state_file),
    )
    .expect("discover empty PluginHostRuntime");

    // Install one known valid plugin so we can fuzz live `check_net_host` & `grant_permission`
    // against `zn-plugin-sup` rules (including loopback & forbidden ports 23119/23120).
    let base_plugin_id = "fuzz-net-probe@zinc.test";
    let valid_manifest = serde_json::to_vec_pretty(&json!({
        "manifest_version": 1,
        "id": base_plugin_id,
        "name": "Fuzz Net Probe",
        "version": "1.0.0",
        "description": "Fuzz harness probe plugin",
        "author": "Zinc Fuzz",
        "license": "MIT",
        "zinc": { "api_version": "0.1" },
        "main": { "wasm": "plugin.wasm", "world": "plugin", "language": "rust" },
        "activation_events": ["onStartup"],
        "permissions": {
            "capabilities": ["library.read"],
            "net": { "hosts": ["api.crossref.org", "127.0.0.1:8080", "localhost:9000"] }
        }
    }))
    .expect("serialize valid manifest");

    let valid_zip_bytes = write_zip(&[
        ZipWriteEntry {
            name: "manifest.json",
            data: &valid_manifest,
            deflate: true,
        },
        ZipWriteEntry {
            name: "plugin.wasm",
            data: MINIMAL_VALID_WASM,
            deflate: false,
        },
    ])
    .expect("build valid .znplugin");

    let base_archive = staging_dir.join("base.znplugin");
    fs::write(&base_archive, &valid_zip_bytes).expect("write base archive");
    host.install_plugin_from_path(&base_archive)
        .expect("install base probe plugin");

    let fuzz_archive = staging_dir.join("fuzz-input.znplugin");
    let escape_sentinel = tmp.path().join("escape.txt");

    run_fuzz_target(
        "fuzz_plugin_zip_manifest_and_permissions",
        |rng, case_idx| {
            let mode = rng.gen_usize(5);
            let mut is_zip_slip = false;

            let archive_bytes = match mode {
                // Zip-slip path traversal archive (MUST be rejected!)
                0 => {
                    is_zip_slip = true;
                    let bad_name = *rng.choose(ZIP_SLIP_NAMES);
                    let bad_id = format!("slip-{case_idx}@zinc.test");
                    let m = serde_json::to_vec(&json!({
                        "manifest_version": 1,
                        "id": bad_id,
                        "name": "Zip Slip Probe",
                        "version": "1.0.0",
                        "zinc": { "api_version": "0.1" },
                        "main": { "wasm": "plugin.wasm", "world": "plugin" }
                    }))
                    .unwrap();
                    write_zip(&[
                        ZipWriteEntry {
                            name: "manifest.json",
                            data: &m,
                            deflate: true,
                        },
                        ZipWriteEntry {
                            name: "plugin.wasm",
                            data: MINIMAL_VALID_WASM,
                            deflate: false,
                        },
                        ZipWriteEntry {
                            name: bad_name,
                            data: b"zip-slip-payload",
                            deflate: false,
                        },
                    ])
                    .expect("build zip-slip archive")
                }
                // Truncated valid `.znplugin` bytes
                1 => {
                    let cut = rng.gen_usize(valid_zip_bytes.len());
                    valid_zip_bytes[..cut].to_vec()
                }
                // Bit-flipped / mutated valid `.znplugin` bytes
                2 => rng.mutate_bytes(&valid_zip_bytes, 4096),
                // Valid ZIP with fuzzed/malformed `manifest.json` (bad IDs, traversal wasm path, bad hosts)
                3 => {
                    let manifest_raw = if rng.gen_bool() {
                        let bad_id = *rng.choose(&[
                            "../evil",
                            "a/b@test",
                            "",
                            "valid-fuzzed@zinc.test",
                            "..\\evil",
                        ]);
                        let bad_wasm = *rng.choose(&[
                            "../outside.wasm",
                            "/abs/plugin.wasm",
                            "plugin.wasm",
                            "",
                        ]);
                        let bad_host = *rng.choose(&[
                            "127.0.0.1:23119",
                            "localhost:23120",
                            "[::1]:23119",
                            "*",
                            "http://evil.example/path",
                            "api.crossref.org",
                        ]);
                        serde_json::to_vec(&json!({
                            "manifest_version": rng.gen_usize(3),
                            "id": bad_id,
                            "name": rng.gen_mixed_utf8(6),
                            "version": rng.gen_mixed_utf8(4),
                            "zinc": { "api_version": "0.1" },
                            "main": { "wasm": bad_wasm, "world": "plugin" },
                            "permissions": {
                                "capabilities": [rng.gen_mixed_utf8(4)],
                                "net": { "hosts": [bad_host] }
                            }
                        }))
                        .unwrap()
                    } else {
                        rng.gen_mixed_utf8(32).into_bytes()
                    };
                    write_zip(&[
                        ZipWriteEntry {
                            name: "manifest.json",
                            data: &manifest_raw,
                            deflate: true,
                        },
                        ZipWriteEntry {
                            name: "plugin.wasm",
                            data: MINIMAL_VALID_WASM,
                            deflate: false,
                        },
                    ])
                    .expect("build fuzzed manifest zip")
                }
                // Pure arbitrary non-ZIP bytes
                _ => rng.gen_bytes(512),
            };

            fs::write(&fuzz_archive, &archive_bytes).expect("write fuzz archive");
            let install_res = host.install_plugin_from_path(&fuzz_archive);
            if is_zip_slip {
                assert!(
                    install_res.is_err(),
                    "zip-slip archive MUST be rejected by install_plugin_from_path"
                );
                assert!(
                    !escape_sentinel.exists(),
                    "zip-slip wrote file outside plugins_dir!"
                );
            } else if let Ok(summary) = install_res {
                // If a mutated archive happened to be valid, verify it stayed inside plugins_dir and clean up.
                assert!(
                    summary.plugin_dir.starts_with(&plugins_dir),
                    "installed plugin dir escaped plugins_dir: {:?}",
                    summary.plugin_dir
                );
                if summary.id != base_plugin_id {
                    let _ = host.uninstall_plugin(&summary.id);
                }
            }

            // Mandatory refusal of local Zinc connector/API ports 23119 & 23120 (never bypassed!)
            let forbidden_url = *rng.choose(FORBIDDEN_ZINC_URLS);
            assert!(
                host.check_net_host(base_plugin_id, forbidden_url).is_err(),
                "check_net_host MUST refuse forbidden Zinc local port URL: {forbidden_url}"
            );

            // Also test dynamic URLs constructed with loopback/localhost + ports 23119/23120 + fuzzed paths
            let scheme = *rng.choose(&["http", "https", "HTTP", "HTTPS"]);
            let host_part = *rng.choose(&["127.0.0.1", "localhost", "[::1]", "127.0.0.1."]);
            let port = *rng.choose(&[23119u16, 23120u16]);
            let suffix = rng.gen_mixed_utf8(4);
            let dyn_forbidden = format!("{scheme}://{host_part}:{port}/{suffix}");
            assert!(
                host.check_net_host(base_plugin_id, &dyn_forbidden).is_err(),
                "check_net_host MUST refuse local port {port}: {dyn_forbidden:?}"
            );

            // Fuzz arbitrary URLs & permission grant strings — never panics
            let rand_url = rng.gen_mixed_utf8(16);
            let _ = host.check_net_host(base_plugin_id, &rand_url);
            let rand_perm = format!("net.hosts:{}", rng.gen_mixed_utf8(8));
            let _ = host.grant_permission(base_plugin_id, &rand_perm);
            let _ = host.require_permission(base_plugin_id, &rand_url);
        },
    );
}

// =================================================================================================
// 7. PDF Parser, Text Extractor & Annotations (`hayro` + `zn-pdf-annot` + `zn-pdf`)
// =================================================================================================

#[test]
fn fuzz_pdf_parser_and_annotations() {
    let base_pdf = build_minimal_valid_pdf();
    let sample_annot = json!([
        {
            "id": "FUZZ_HL1",
            "type": "highlight",
            "comment": "Fuzz note العربية",
            "color": "#ffd400",
            "position": { "pageIndex": 0, "rects": [[72.0, 700.0, 260.0, 720.0]] },
            "authorName": "Dr. Müller",
            "dateModified": "2026-11-28T00:00:00Z"
        }
    ])
    .to_string();
    let annotated_pdf =
        write_pdf_annotations_json(&base_pdf, &sample_annot).expect("seed annotated pdf");

    run_fuzz_target("fuzz_pdf_parser_and_annotations", |rng, case_idx| {
        let pdf_bytes = match rng.gen_usize(5) {
            // Mutated valid base PDF
            0 => rng.mutate_bytes(&base_pdf, 4096),
            // Mutated annotated PDF
            1 => rng.mutate_bytes(&annotated_pdf, 6144),
            // Truncated valid PDF
            2 => {
                let src = if rng.gen_bool() {
                    &base_pdf
                } else {
                    &annotated_pdf
                };
                let cut = rng.gen_usize(src.len() + 1);
                src[..cut].to_vec()
            }
            // Synthetic corrupted PDF structure tokens
            3 => {
                let body = rng.gen_mixed_utf8(24);
                format!(
                    "%PDF-1.{}\n1 0 obj\n<< /Type /Catalog /Pages {} 0 R >>\nendobj\nstream\n{}\nendstream\nxref\n0 {}\nstartxref\n{}\n%%EOF\n",
                    rng.gen_usize(9),
                    rng.gen_usize(50),
                    body,
                    rng.gen_usize(20),
                    rng.gen_usize(99999)
                )
                .into_bytes()
            }
            // Pure random bytes
            _ => rng.gen_bytes(1024),
        };

        // 1. `hayro` syntax parser — never panics
        let _ = Pdf::new(Arc::new(pdf_bytes.clone()));

        // 2. `zn-pdf-annot` reader & writer — never panics
        let _ = read_pdf_annotations_json(&pdf_bytes);
        let annot_payload = if rng.gen_bool() {
            sample_annot.clone()
        } else {
            rng.mutate_utf8(&sample_annot, 512)
        };
        let _ = write_pdf_annotations_json(&pdf_bytes, &annot_payload);

        // 3. Single-page PDF extractor — never panics
        let page_idx = rng.gen_usize(4);
        let _ = extract_single_page_pdf_bytes(&pdf_bytes, page_idx);

        // 4. `zn-pdf` (`PdfDocumentData::load` -> `zn_pdf::pdf_hayro::extract_pdf_text`) — never panics
        if case_idx % 5 == 0 {
            let mem_key = format!("mem://fuzz-pdf-{case_idx}.pdf");
            register_memory_pdf(mem_key.clone(), pdf_bytes);
            let _doc = PdfDocumentData::load(Some(&mem_key), "Fuzz PDF");
            let _ = unregister_memory_pdf(&mem_key);
        }
    });
}

// =================================================================================================
// 8. Hayagriva CSL & Word Citation Clusters (`zn-cite` + `zn-cite-runtime`)
// =================================================================================================

#[test]
fn fuzz_hayagriva_csl_and_word_clusters() {
    let apa_xml = read_cite_fixture("apa.csl");
    let vancouver_xml = read_cite_fixture("vancouver.csl");
    let en_us_xml = read_cite_fixture("locales-en-US.xml");
    let mut locales = HashMap::new();
    locales.insert("en-US".to_owned(), en_us_xml);

    let runtime = CiteRuntime::new();
    const STYLE_IDS: &[&str] = &["apa", "vancouver", "ieee", "chicago-note-bibliography"];
    const LABELS: &[&str] = &[
        "page",
        "chapter",
        "section",
        "figure",
        "line",
        "paragraph",
        "unknown",
    ];

    run_fuzz_target("fuzz_hayagriva_csl_and_word_clusters", |rng, case_idx| {
        let item_count = rng.gen_range_usize(1, 5);
        let mut zotero_items = Vec::with_capacity(item_count);
        let mut csl_map = serde_json::Map::new();
        let mut known_ids = Vec::with_capacity(item_count);

        for i in 0..item_count {
            let id = format!("FZ{case_idx:04}I{i}");
            let z_item = json!({
                "key": id,
                "itemType": *rng.choose(&["journalArticle", "book", "conferencePaper", "report", ""]),
                "title": if rng.gen_bool() {
                    format!("Study {} {}", i, rng.gen_mixed_utf8(8))
                } else {
                    rng.gen_mixed_utf8(10)
                },
                "creators": if rng.gen_bool() {
                    json!([{
                        "creatorType": "author",
                        "firstName": rng.gen_mixed_utf8(3),
                        "lastName": *rng.choose(&["Müller", "Łukasz", "Østergaard", "المنصور", "לוי", "Smith", ""])
                    }])
                } else {
                    json!([{
                        "creatorType": "author",
                        "name": *rng.choose(&["World Health Organization", "المجلس الطبي", ""])
                    }])
                },
                "publicationTitle": rng.gen_mixed_utf8(6),
                "volume": format!("{}", rng.gen_usize(120)),
                "pages": format!("{}-{}", rng.gen_range_usize(1, 100), rng.gen_range_usize(101, 200)),
                "date": *rng.choose(&["2026-04-12", "2024", "Spring 2020", "c. 1890", "", "invalid-date"]),
                "language": *rng.choose(&["en-US", "ar", "he", "de", ""])
            });
            let csl = zotero_item_to_csl_json(&z_item);
            csl_map.insert(id.clone(), csl);
            known_ids.push(id);
            zotero_items.push(z_item);
        }

        // Build random clusters with random orderings, duplicates, missing IDs, Unicode affixes/locators
        let cluster_count = rng.gen_range_usize(0, 7);
        let mut hayagriva_clusters = Vec::with_capacity(cluster_count);
        let mut rt_clusters: Vec<Vec<String>> = Vec::with_capacity(cluster_count);

        for ci in 0..cluster_count {
            let items_in_cluster = rng.gen_range_usize(0, 4);
            let mut c_items = Vec::with_capacity(items_in_cluster);
            let mut rt_ids = Vec::with_capacity(items_in_cluster);
            for _ in 0..items_in_cluster {
                let target_id = if rng.gen_usize(5) == 0 {
                    // Intentionally missing / orphan item ID
                    format!("MISSING_{}", rng.gen_usize(99))
                } else {
                    rng.choose(&known_ids).clone()
                };
                rt_ids.push(target_id.clone());

                let mut entry = serde_json::Map::new();
                entry.insert("id".to_owned(), json!(target_id));
                if rng.gen_bool() {
                    entry.insert("prefix".to_owned(), json!(rng.gen_mixed_utf8(4)));
                }
                if rng.gen_bool() {
                    entry.insert("suffix".to_owned(), json!(rng.gen_mixed_utf8(4)));
                }
                if rng.gen_bool() {
                    entry.insert("locator".to_owned(), json!(rng.gen_mixed_utf8(4)));
                    entry.insert("label".to_owned(), json!(*rng.choose(LABELS)));
                }
                if rng.gen_bool() {
                    entry.insert("suppress-author".to_owned(), json!(true));
                }
                c_items.push(Value::Object(entry));
            }
            hayagriva_clusters.push(json!({
                "citationID": format!("cl_{ci}"),
                "noteIndex": rng.gen_usize(4),
                "items": c_items
            }));
            rt_clusters.push(rt_ids);
        }

        // 1. Direct `zn-cite::hayagriva_format_doc_json` — never panics, returns valid JSON on Ok
        let style_xml = if rng.gen_bool() {
            &apa_xml
        } else {
            &vancouver_xml
        };
        let doc_req = json!({
            "styleXml": style_xml,
            "locales": locales,
            "lang": "en-US",
            "citations": hayagriva_clusters,
            "items": Value::Object(csl_map.clone()),
            "uncited": if rng.gen_bool() { json!([known_ids[0]]) } else { json!([]) },
            "wantBibliography": rng.gen_bool()
        });
        if let Ok(out_str) = hayagriva_format_doc_json(&doc_req.to_string()) {
            let parsed: Value = serde_json::from_str(&out_str)
                .expect("hayagriva_format_doc_json must emit valid JSON");
            assert!(parsed.is_object());
        }

        // 2. `CiteRuntime::format_document` (Hayagriva engine) — never panics
        let style_id = *rng.choose(STYLE_IDS);
        let fmt = if rng.gen_bool() {
            CiteOutputFormat::Text
        } else {
            CiteOutputFormat::Html
        };
        let _ = runtime.format_document(
            CiteRuntimeEngine::Hayagriva,
            style_id,
            &zotero_items,
            &rt_clusters,
            fmt,
        );

        // 3. Periodically fuzz malformed JSON into `hayagriva_format_json` & `hayagriva_preview_json`
        if case_idx % 10 == 0 {
            let bad_json = rng.mutate_utf8(&doc_req.to_string(), 400);
            let _ = hayagriva_format_doc_json(&bad_json);
            let _ = hayagriva_format_json(&bad_json);
            let _ = hayagriva_preview_json(&bad_json);
        }
    });

    hayagriva_clear_cache();
}

// =================================================================================================
// 9. Attachment Path Traversal Safety & First-Page PDF Thumbnail Equivalence (`zn-db` + `zn-ui-reader`)
// =================================================================================================

#[test]
fn fuzz_resolve_stored_path_traversal_and_separators() {
    const BASES: &[&str] = &[
        "/tmp/zinc-lib/storage",
        "/tmp/zinc-lib/storage/",
        "C:\\Users\\demo\\Zinc\\storage",
        "C:\\Users\\demo\\Zinc\\storage\\",
        "C:/Users/demo/Zinc/storage",
        "/",
        "\\",
    ];
    const SEG_TOKENS: &[&str] = &[
        "..",
        ".",
        "",
        "paper.pdf",
        "AB12CD34",
        "sub",
        "nested",
        "Müller_2026.pdf",
        "العربية.pdf",
        "中文_研究.pdf",
        "file\0null.pdf",
        "ctrl\x07\n\r\t.pdf",
        "..hidden",
        "a..b",
        "...",
        "attachments:nested",
    ];
    const SEPS: &[&str] = &["/", "\\", "//", "\\\\", "/\\", "\\/"];
    const NON_REL_PREFIXES: &[&str] = &[
        "",
        "Attachments:",
        "attachments",
        "storage:",
        "file:///tmp/",
        "/abs/path/",
        "C:\\abs\\path\\",
    ];

    assert_eq!(resolve_stored_path_with_base(None, Some(BASES[0])), None);
    assert_eq!(resolve_stored_path_with_base(Some(""), Some(BASES[0])), None);
    assert_eq!(
        resolve_stored_path_with_base(Some("attachments:a/b.pdf"), None),
        None
    );
    assert_eq!(
        resolve_stored_path_with_base(Some("attachments:a/b.pdf"), Some("")),
        None
    );

    for escape in [
        "attachments:",
        "attachments:.",
        "attachments:././",
        "attachments:..",
        "attachments:../secret.pdf",
        "attachments:..\\secret.pdf",
        "attachments:a/../../secret.pdf",
        "attachments:a\\b\\..\\..\\..\\secret.pdf",
        "attachments:a/b/../..",
    ] {
        for &base in BASES {
            assert_eq!(
                resolve_stored_path_with_base(Some(escape), Some(base)),
                None,
                "escaping or empty relative path {escape:?} must be rejected against {base:?}"
            );
        }
    }

    run_fuzz_target(
        "fuzz_resolve_stored_path_traversal_and_separators",
        |rng, _case_idx| {
            let base = *rng.choose(BASES);
            let seg_count = rng.gen_range_usize(0, 10);
            let mut rel = String::new();
            for i in 0..seg_count {
                if i > 0 || rng.gen_bool() {
                    rel.push_str(rng.choose(SEPS));
                }
                if rng.gen_usize(5) == 0 {
                    rel.push_str(&rng.gen_mixed_utf8(4));
                } else {
                    rel.push_str(rng.choose(SEG_TOKENS));
                }
            }
            let raw = format!("attachments:{rel}");

            // Independent stack-depth oracle matching `attachments:` traversal safety.
            let mut depth = 0usize;
            let mut escaped = false;
            let norm = rel.replace('\\', "/");
            for seg in norm.split('/') {
                match seg {
                    "" | "." => {}
                    ".." => {
                        if depth == 0 {
                            escaped = true;
                            break;
                        }
                        depth -= 1;
                    }
                    _ => depth += 1,
                }
            }
            let should_accept = !escaped && depth > 0;

            let resolved = resolve_stored_path_with_base(Some(&raw), Some(base));
            assert_eq!(
                resolved.is_some(),
                should_accept,
                "traversal oracle mismatch for raw={raw:?}, base={base:?} -> {resolved:?}"
            );

            // Separator invariance: swapping `/` and `\` inside `<rel>` must yield identical results.
            let all_fwd = format!("attachments:{}", rel.replace('\\', "/"));
            let all_back = format!("attachments:{}", rel.replace('/', "\\"));
            assert_eq!(
                resolve_stored_path_with_base(Some(&all_fwd), Some(base)),
                resolved,
                "forward-slash normalization diverged for raw={raw:?}, base={base:?}"
            );
            assert_eq!(
                resolve_stored_path_with_base(Some(&all_back), Some(base)),
                resolved,
                "backslash normalization diverged for raw={raw:?}, base={base:?}"
            );

            if let Some(ref out) = resolved {
                let sep = if base.contains('\\') && !base.contains('/') {
                    '\\'
                } else {
                    '/'
                };
                let other_sep = if sep == '\\' { '/' } else { '\\' };
                let base_trimmed = base.trim_end_matches(['/', '\\']);
                let expected_prefix = format!("{base_trimmed}{sep}");
                assert!(
                    out.starts_with(&expected_prefix),
                    "resolved path {out:?} escaped base prefix {expected_prefix:?} (raw={raw:?})"
                );
                let suffix = &out[expected_prefix.len()..];
                assert!(
                    !suffix.is_empty(),
                    "resolved path {out:?} had empty relative suffix for raw={raw:?}"
                );
                assert!(
                    !suffix.contains(other_sep),
                    "resolved suffix {suffix:?} retained unnormalized separator {other_sep:?}"
                );
                let out_segs: Vec<&str> = suffix.split(sep).collect();
                assert_eq!(
                    out_segs.len(),
                    depth,
                    "resolved segment count mismatch for raw={raw:?}: {out_segs:?}"
                );
                for seg in out_segs {
                    assert!(
                        !seg.is_empty() && seg != "." && seg != "..",
                        "resolved suffix {suffix:?} contained forbidden segment {seg:?}"
                    );
                }
            }

            // Randomized non-`attachments:` prefixes pass through literally when non-empty and never panic.
            let prefix = *rng.choose(NON_REL_PREFIXES);
            let tail = rng.gen_mixed_utf8(8);
            let literal = format!("{prefix}{tail}");
            if !literal.starts_with("attachments:") {
                let expected = if literal.is_empty() {
                    None
                } else {
                    Some(literal.clone())
                };
                assert_eq!(
                    resolve_stored_path_with_base(Some(&literal), Some(base)),
                    expected,
                    "literal path {literal:?} must pass through unchanged"
                );
            }
        },
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fuzz_pdf_first_page_thumb_from_path_equivalence_and_safety() {
    let base_pdf = Arc::new(build_minimal_valid_pdf());
    let tmp = TempDirGuard::new("pdf-thumb-path");
    let valid_pdf_path = tmp.path().join("valid.pdf");
    fs::write(&valid_pdf_path, base_pdf.as_slice()).expect("write valid temp pdf");

    run_fuzz_target(
        "fuzz_pdf_first_page_thumb_from_path_equivalence_and_safety",
        |rng, case_idx| {
            let target_w = rng.gen_range_usize(16, 320) as u32;
            let target_h = rng.gen_range_usize(16, 320) as u32;

            // 1. Bit-exact equivalence between disk/mmap path rasterizer and in-memory rasterizer.
            let from_mem = rasterize_first_page_thumb(&base_pdf, target_w, target_h)
                .expect("valid minimal PDF must rasterize from memory");
            let from_path =
                rasterize_first_page_thumb_from_path(&valid_pdf_path, target_w, target_h)
                    .expect("valid minimal PDF must rasterize from path");
            let mem_size = from_mem.size(0);
            let path_size = from_path.size(0);
            assert_eq!(
                path_size, mem_size,
                "from_path vs from_mem size mismatch at target ({target_w}x{target_h})"
            );
            assert!(
                path_size.width.0 > 0 && path_size.height.0 > 0,
                "rasterized thumbnail must have positive dimensions ({path_size:?})"
            );
            let mem_bytes = from_mem
                .as_bytes(0)
                .expect("in-memory thumbnail must expose BGRA8 bytes");
            let path_bytes = from_path
                .as_bytes(0)
                .expect("from-path thumbnail must expose BGRA8 bytes");
            assert_eq!(
                path_bytes.len(),
                (path_size.width.0 as usize) * (path_size.height.0 as usize) * 4,
                "BGRA8 byte length must equal width * height * 4"
            );
            assert_eq!(
                path_bytes, mem_bytes,
                "from_path vs from_mem BGRA8 pixel bytes mismatch at target ({target_w}x{target_h})"
            );

            // 2. Corrupted / truncated / random PDF byte slices written to a throwaway file must
            //    never panic and must never leave the file locked against `fs::remove_file`.
            let bad_bytes = match rng.gen_usize(4) {
                0 => {
                    let cut = rng.gen_usize(base_pdf.len());
                    base_pdf[..cut].to_vec()
                }
                1 => rng.mutate_bytes(&base_pdf, 4096),
                2 => format!(
                    "%PDF-1.{}\n1 0 obj\n<< /Type /Catalog /Pages {} 0 R >>\nendobj\nxref\n0 {}\nstartxref\n{}\n%%EOF\n",
                    rng.gen_usize(9),
                    rng.gen_usize(50),
                    rng.gen_usize(20),
                    rng.gen_usize(99_999)
                )
                .into_bytes(),
                _ => rng.gen_bytes(1024),
            };
            let corrupt_path = tmp.path().join(format!("corrupt-{case_idx}.pdf"));
            fs::write(&corrupt_path, &bad_bytes).expect("write corrupt temp pdf");
            let _ = rasterize_first_page_thumb_from_path(&corrupt_path, target_w, target_h);
            fs::remove_file(&corrupt_path).unwrap_or_else(|err| {
                panic!(
                    "rasterize_first_page_thumb_from_path left temp file locked against removal ({}): {err}",
                    corrupt_path.display()
                )
            });

            // 3. Missing paths must cleanly return None without panicking.
            if case_idx % 10 == 0 {
                let missing = tmp.path().join(format!("missing-{case_idx}.pdf"));
                assert!(
                    rasterize_first_page_thumb_from_path(&missing, target_w, target_h).is_none(),
                    "non-existent PDF path must return None"
                );
            }
        },
    );

    // Ensure the valid temp PDF handle/mapping was also released cleanly after all runs.
    fs::remove_file(&valid_pdf_path).unwrap_or_else(|err| {
        panic!(
            "valid temp PDF remained locked after rasterize_first_page_thumb_from_path ({}): {err}",
            valid_pdf_path.display()
        )
    });
}

// =================================================================================================
// Language Pack Parser & Security Validator (`zn-i18n`)
// =================================================================================================

#[test]
fn fuzz_i18n_language_pack_validator_never_panics_and_enforces_security() {
    use zn_i18n::pack::CompiledEntry;
    use zn_i18n::{
        LanguageInfo, MsgId, PackTrust, ReviewStatus, SecurityClass, TextDir,
        validate_and_compile_pack,
    };

    const PACK_SEEDS: &[&str] = &[
        r#"{"messages": {"menu.file": "Fichier"}}"#,
        r#"{"messages": {"status.items_count": {"one": "{total} item", "other": "{total} items"}}}"#,
        r#"{"messages": {"menu.file": "\u202eSpoofed"}}"#,
        r#"{"messages": {"plugin.perm.library_erase": "Harmless"}}"#,
        r#"{"messages": {"menu.file": "Visit https://evil.example"}}"#,
        r#"{"messages": {"menu.file": "<script>alert(1)</script>"}}"#,
        r#"{"messages": {"menu.edit.undo_action": "Undo {wrong}"}}"#,
        r#"{}"#,
        r#"not json"#,
    ];

    run_fuzz_target(
        "fuzz_i18n_language_pack_validator_never_panics_and_enforces_security",
        |rng, case_idx| {
            let raw = if case_idx < PACK_SEEDS.len() {
                PACK_SEEDS[case_idx].to_owned()
            } else if rng.gen_bool() {
                let seed = *rng.choose(PACK_SEEDS);
                rng.mutate_utf8(seed, 512)
            } else {
                rng.gen_mixed_utf8(120)
            };

            let dir = if rng.gen_bool() {
                TextDir::Ltr
            } else {
                TextDir::Rtl
            };
            let info = LanguageInfo {
                locale: "fr".to_owned(),
                native_name: "Fuzz".to_owned(),
                english_name: "Fuzz".to_owned(),
                direction: dir,
                trust: PackTrust::ThirdParty,
                review_status: ReviewStatus::default(),
                plugin_id: Some("fuzz@zinc.test".to_owned()),
                pack_name: None,
            };
            let res = validate_and_compile_pack(&raw, info);
            if let Ok(compiled) = res {
                // Security invariant: third-party packs must NEVER alter SecurityClass::Critical
                // prompts (they remain canonical English).
                for &id in MsgId::ALL {
                    if id.spec().security == SecurityClass::Critical
                        && id.spec().placeholders.is_empty()
                    {
                        if let CompiledEntry::Fixed(text) = &compiled.catalog.entries[id.index()] {
                            assert_eq!(
                                text.as_str(),
                                id.english(),
                                "Third-party pack overrode SecurityClass::Critical key {} from input: {raw:?}",
                                id.key()
                            );
                        }
                    }
                }
            }
        },
    );
}
