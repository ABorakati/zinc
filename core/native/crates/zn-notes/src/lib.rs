//! Pure-Rust Note HTML <-> GFM Markdown converter, sanitizer, and fast
//! single-pass plain-text/title extractor for Zinc.
//!
//! Designed as a 100% pure-Rust, zero-`unsafe`, `wasm32-unknown-unknown`-compatible
//! replacement for `turndown`, `turndown-plugin-gfm`, `marked`, and `linkedom`
//! note conversions.

#![forbid(unsafe_code)]

pub mod html_to_md;
pub mod md_to_html;
pub mod sanitize;

use zn_base::error::CoreResult;

pub use crate::html_to_md::html_to_markdown;
pub use crate::md_to_html::markdown_to_html;
pub use crate::sanitize::{is_simple_note_html, note_plain_text_and_title, note_wrapper};

/// Convert a JSON array of note HTML strings into a JSON array of GFM Markdown
/// strings in one native call (minimizing FFI/WASM boundary crossings for bulk
/// note export or rendering).
pub fn batch_html_to_markdown_json(htmls_json: &str) -> CoreResult<String> {
    let htmls: Vec<String> = serde_json::from_str(htmls_json)?;
    let markdowns: Vec<String> = htmls.iter().map(|h| html_to_markdown(h)).collect();
    Ok(serde_json::to_string(&markdowns)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_headings_and_paragraphs() {
        let html = "<h1>Heading 1</h1><h2>Heading 2</h2><h3>Heading 3</h3><h4>Heading 4</h4><h5>Heading 5</h5><h6>Heading 6</h6><p>Plain paragraph with \"quotes\" and 'apostrophes'.</p>";
        let md = html_to_markdown(html);
        assert_eq!(
            md,
            "# Heading 1\n\n## Heading 2\n\n### Heading 3\n\n#### Heading 4\n\n##### Heading 5\n\n###### Heading 6\n\nPlain paragraph with \"quotes\" and 'apostrophes'."
        );
        let back = markdown_to_html(&md);
        assert!(back.contains("<h1>Heading 1</h1>"));
        assert!(back.contains("<h6>Heading 6</h6>"));
        assert!(back.contains("<p>Plain paragraph with \"quotes\" and 'apostrophes'.</p>"));
        assert_eq!(html_to_markdown(&back), md);
    }

    #[test]
    fn roundtrip_inline_formatting_and_sub_sup() {
        let html = "<p>Plain <strong>bold</strong> <em>italic</em> <s>strike</s> <code>code</code> and <strong><em>both</em></strong>.</p><p><strong>bold <em>then italic</em> then bold</strong></p><p>H<sub>2</sub>O and E = mc<sup>2</sup></p>";
        let md = html_to_markdown(html);
        assert!(md.contains("**bold**"));
        assert!(md.contains("*italic*"));
        assert!(md.contains("~~strike~~"));
        assert!(md.contains("`code`"));
        assert!(md.contains("***both***"));
        assert!(md.contains("**bold *then italic* then bold**"));
        assert!(md.contains("H<sub>2</sub>O and E = mc<sup>2</sup>"));

        let back = markdown_to_html(&md);
        assert!(back.contains("<strong>bold</strong>"));
        assert!(back.contains("<em>italic</em>"));
        assert!(back.contains("<del>strike</del>"));
        assert!(back.contains("<code>code</code>"));
        assert!(back.contains("<strong><em>both</em></strong>"));
        assert!(back.contains("<strong>bold <em>then italic</em> then bold</strong>"));
        assert!(back.contains("H<sub>2</sub>O and E = mc<sup>2</sup>"));
        assert_eq!(html_to_markdown(&back), md);
    }

    #[test]
    fn roundtrip_nested_and_ordered_and_task_lists() {
        let html = "<ul><li><p>one</p><ul><li><p>nested a</p><ul><li><p>deep</p></li></ul></li><li><p>nested b</p></li></ul></li><li><p>two</p></li></ul><ol start=\"3\"><li><p>three</p></li><li><p>four</p></li></ol><ul><li><input type=\"checkbox\" checked> Done</li><li><input type=\"checkbox\"> Todo</li></ul>";
        let md = html_to_markdown(html);
        assert!(md.contains("- one\n  - nested a\n    - deep\n  - nested b\n- two"));
        assert!(md.contains("3. three\n4. four"));
        assert!(md.contains("- [x] Done\n- [ ] Todo"));

        let back = markdown_to_html(&md);
        assert!(back.contains("<ol start=\"3\">"));
        assert!(back.contains("<input checked=\"\" disabled=\"\" type=\"checkbox\"> Done"));
        assert!(back.contains("<input disabled=\"\" type=\"checkbox\"> Todo"));
        assert_eq!(html_to_markdown(&back), md);
    }

    #[test]
    fn roundtrip_gfm_table_with_alignment() {
        let html = "<table><thead><tr><th>Name</th><th align=\"center\">Role</th><th align=\"right\">Score</th></tr></thead><tbody><tr><td>Alice</td><td align=\"center\">Lead</td><td align=\"right\">98</td></tr><tr><td>Bob</td><td align=\"center\">Dev</td><td align=\"right\">87</td></tr></tbody></table>";
        let md = html_to_markdown(html);
        assert_eq!(
            md,
            "| Name | Role | Score |\n| --- | :---: | ---: |\n| Alice | Lead | 98 |\n| Bob | Dev | 87 |"
        );

        let back = markdown_to_html(&md);
        assert!(back.contains("<table>"));
        assert!(back.contains("<th align=\"center\">Role</th>"));
        assert!(back.contains("<td align=\"right\">98</td>"));
        assert_eq!(html_to_markdown(&back), md);
    }

    #[test]
    fn roundtrip_code_fences_and_inline_backticks() {
        let html = "<pre><code class=\"language-rust\">fn main() {\n    println!(\"hi\");\n}\n</code></pre><p>Use <code>a`b</code> carefully.</p>";
        let md = html_to_markdown(html);
        assert!(md.contains("```rust\nfn main() {\n    println!(\"hi\");\n}\n```"));
        assert!(md.contains("Use ``a`b`` carefully."));

        let back = markdown_to_html(&md);
        assert!(back.contains("<pre><code class=\"language-rust\">fn main() {\n    println!(\"hi\");\n}\n</code></pre>"));
        assert!(back.contains("<code>a`b</code>"));
        assert_eq!(html_to_markdown(&back), md);
    }

    #[test]
    fn roundtrip_blockquotes_and_hr_and_br() {
        let html = "<blockquote><p>First line.</p><blockquote><p>Nested quote.</p></blockquote></blockquote><hr><p>Line one<br>Line two</p>";
        let md = html_to_markdown(html);
        assert!(md.contains("> First line.\n>\n> > Nested quote."));
        assert!(md.contains("\n\n---\n\n"));
        assert!(md.contains("Line one  \nLine two"));

        let back = markdown_to_html(&md);
        assert!(back.contains("<blockquote>"));
        assert!(back.contains("<hr>"));
        assert!(back.contains("<p>Line one<br>Line two</p>"));
        assert_eq!(html_to_markdown(&back), md);
    }

    #[test]
    fn roundtrip_links_images_and_autolinks() {
        let html = "<p>See <a href=\"https://example.org/a?x=1&amp;y=2\" title=\"Docs\">Example</a> and <a href=\"zotero://select/library/items/ABCD1234\">Zotero</a>.</p><p><img src=\"https://example.org/fig.png\" alt=\"Figure 1\"></p>";
        let md = html_to_markdown(html);
        assert!(md.contains("[Example](https://example.org/a?x=1&y=2 \"Docs\")"));
        assert!(md.contains("[Zotero](zotero://select/library/items/ABCD1234)"));
        assert!(md.contains("![Figure 1](https://example.org/fig.png)"));

        let back = markdown_to_html(&md);
        assert!(back
            .contains("<a href=\"https://example.org/a?x=1&amp;y=2\" title=\"Docs\">Example</a>"));
        assert!(back.contains("<a href=\"zotero://select/library/items/ABCD1234\">Zotero</a>"));
        assert!(back.contains("<img src=\"https://example.org/fig.png\" alt=\"Figure 1\">"));
        assert_eq!(html_to_markdown(&back), md);

        // Autolinks
        let auto = markdown_to_html("Visit https://example.org/test. Or <user@example.com>.");
        assert!(auto.contains("<a href=\"https://example.org/test\">https://example.org/test</a>."));
        assert!(auto.contains("<a href=\"mailto:user@example.com\">user@example.com</a>."));
    }

    #[test]
    fn html_entities_and_xss_sanitization() {
        let html = "<script>alert('xss')</script><style>body{color:red}</style><p>Entities: &amp; &lt;tag&gt; &quot;quoted&quot; &#65; &#x1F600; a&nbsp;b</p><p><a href=\"javascript:alert(1)\">click</a></p>";
        let md = html_to_markdown(html);
        assert!(!md.contains("alert"));
        assert!(!md.contains("color:red"));
        assert!(md.contains("Entities: & <tag> \"quoted\" A 😀 a b"));
        assert!(!md.contains("javascript:"));
        assert!(md.contains("click"));

        // Safe HTML escaping in md_to_html
        let safe_html = markdown_to_html(
            "Raw <script>alert(1)</script> & [bad](javascript:evil()) & ![bad](javascript:evil())",
        );
        assert!(!safe_html.contains("<script>"));
        assert!(safe_html.contains("&lt;script&gt;"));
        assert!(!safe_html.contains("javascript:"));
    }

    #[test]
    fn intraword_underscores_not_italicized() {
        let html = markdown_to_html("foo_bar_baz and _italic_ and __bold__");
        assert_eq!(
            html,
            "<p>foo_bar_baz and <em>italic</em> and <strong>bold</strong></p>"
        );
    }

    #[test]
    fn batch_html_to_markdown_json_works() {
        let input = serde_json::json!([
            "<h1>Title</h1><p>Body</p>",
            "<ul><li>One</li><li>Two</li></ul>",
            ""
        ])
        .to_string();
        let out_json = batch_html_to_markdown_json(&input).unwrap();
        let out: Vec<String> = serde_json::from_str(&out_json).unwrap();
        assert_eq!(out, vec!["# Title\n\nBody", "- One\n- Two", ""]);

        assert!(batch_html_to_markdown_json("not json").is_err());
    }

    #[test]
    fn note_plain_text_and_title_single_pass() {
        let html = "<div data-schema-version=\"10\"><h1>First Heading &amp; Notes</h1><p>Second <strong>paragraph</strong> with &lt;tags&gt;.</p><script>ignore()</script></div>";
        let (plain, title) = note_plain_text_and_title(html);
        assert_eq!(title, "First Heading & Notes");
        assert_eq!(plain, "First Heading & Notes Second paragraph with <tags>.");

        // <br> inside first block stays on title line separated by space
        let (p2, t2) = note_plain_text_and_title("<p>Line A<br/>Line B</p><p>Next</p>");
        assert_eq!(t2, "Line A Line B");
        assert_eq!(p2, "Line A Line B Next");

        // Long title capped at 120 Unicode scalar values
        let long_html = format!("<p>{}</p>", "é".repeat(200));
        let (p3, t3) = note_plain_text_and_title(&long_html);
        assert_eq!(t3.chars().count(), 120);
        assert_eq!(p3.chars().count(), 200);

        assert_eq!(
            note_plain_text_and_title(""),
            (String::new(), String::new())
        );
    }

    #[test]
    fn simple_note_html_and_wrapper() {
        let wrapped = "<div data-schema-version=\"9\"><p>Hello <strong>world</strong></p></div>";
        assert!(is_simple_note_html(wrapped));
        assert_eq!(
            note_wrapper(wrapped),
            ("<div data-schema-version=\"9\">", "</div>")
        );

        let rich =
            "<div data-schema-version=\"10\"><p><span class=\"highlight\">hi</span></p></div>";
        assert!(!is_simple_note_html(rich));
        assert_eq!(note_wrapper("<p>no wrapper</p>"), ("", ""));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn converts_all_native_note_fixtures_cleanly() {
        let fixtures_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../core/native/crates/zn-richtext/tests/fixtures/html");
        assert!(
            fixtures_dir.is_dir(),
            "fixtures dir missing: {}",
            fixtures_dir.display()
        );

        let mut entries: Vec<_> = std::fs::read_dir(&fixtures_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "html"))
            .collect();
        entries.sort_by_key(|e| e.file_name());
        assert!(
            entries.len() >= 14,
            "expected at least 14 HTML fixtures, found {}",
            entries.len()
        );

        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let html = std::fs::read_to_string(entry.path()).unwrap();

            // 1. HTML -> Markdown succeeds and is non-empty
            let md = html_to_markdown(&html);
            assert!(!md.is_empty(), "fixture {name} produced empty markdown");

            // 2. Markdown -> HTML succeeds and is non-empty
            let roundtripped_html = markdown_to_html(&md);
            assert!(
                !roundtripped_html.is_empty(),
                "fixture {name} produced empty roundtripped html"
            );

            // 3. Plain text and title extraction succeeds
            let (plain, title) = note_plain_text_and_title(&html);
            if name != "09-images.html" {
                assert!(
                    !plain.is_empty(),
                    "fixture {name} produced empty plain text"
                );
                assert!(!title.is_empty(), "fixture {name} produced empty title");
            }

            // 4. Fixture-specific assertions
            match name.as_str() {
                "01-headings-paragraphs.html" => {
                    assert!(md.contains("# Heading one"));
                    assert!(md.contains("###### Heading six"));
                    assert!(md.contains("Entities: & <tag> \"quoted\" café 中文 😀"));
                    assert_eq!(title, "Heading one");
                }
                "02-inline-marks.html" => {
                    assert!(md.contains("**bold**"));
                    assert!(md.contains("*italic*"));
                    assert!(md.contains("~~strike~~"));
                    assert!(md.contains("`code`"));
                    assert!(md.contains("**bold *then italic* then bold**"));
                    assert!(md.contains("**`bold code`**"));
                }
                "03-script-colours.html" => {
                    assert!(md.contains("H<sub>2</sub>O and E = mc<sup>2</sup>"));
                    assert!(md.contains("hex red"));
                    assert!(md.contains("**bold red**"));
                }
                "04-links.html" => {
                    assert!(md.contains("[link](https://example.org/path?q=1&r=2#frag)"));
                    assert!(md.contains("[titled link](https://example.org/ \"With title\")"));
                    assert!(md.contains("[zotero link](zotero://select/library/items/AAAA1111)"));
                }
                "05-lists.html" => {
                    assert!(md.contains("- one\n  - nested a\n    - deep\n  - nested b\n- two"));
                    assert!(md.contains("3. three\n4. four\n   1. four-one"));
                }
                "06-quote-code.html" => {
                    assert!(md.contains("> Quoted first."));
                    assert!(md.contains("> > Nested quote"));
                    assert!(md.contains("```\nfunction f() {"));
                    assert!(md.contains("leading tab and <tags> & entities"));
                }
                "07-math.html" => {
                    assert!(md.contains("$x^2 + y^2 = z^2$"));
                    assert!(md.contains(r"$\frac{a}{b}$"));
                    assert!(md.contains("$$\\int_0^1"));
                }
                "08-table.html" => {
                    assert!(md.contains("| Wide header |"));
                    assert!(md.contains("| --- | --- | --- |"));
                    assert!(md.contains("b2 **bold**"));
                }
                "09-images.html" => {
                    assert!(md.contains("![A figure](data:image/png;base64,"));
                    assert!(md.contains("Inline ![](data:image/png;base64,"));
                    assert!(roundtripped_html.contains("<img src=\"data:image/png;base64,"));
                }
                "10-rules-breaks.html" => {
                    assert!(md.contains("Line one  \nline two  \nline three"));
                    assert!(md.contains("\n\n---\n\n"));
                }
                "11-citations.html" => {
                    assert!(md.contains("(Smith, 2020, p. 12)"));
                    assert!(md.contains("Jones et al., 2019"));
                }
                "12-annotations.html" => {
                    assert!(md.contains("\"A highlighted quotation\""));
                    assert!(md.contains("underlined **with bold** inside"));
                }
                "13-unknown-element.html" => {
                    assert!(md.contains("custom **inner**"));
                    assert!(md.contains("font"));
                }
                "14-wrapper-marks-and-odd-forms.html" => {
                    assert!(md.contains("**bold highlight**"));
                    assert!(md.contains("*italic underline*"));
                    assert!(md.contains("1. negative start\n2. next"));
                }
                _ => {}
            }
        }
    }
}
