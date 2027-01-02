//! Take the number out of the reference list of a citation style, for references that are copied one by one.
//!
//! In a style, the number is always the variable `citation-number`. It counts the references of a document, so it says
//! nothing about a reference on its own.

use crate::styles::extract_attr;

/// The style without the numbers of its reference list. `None` when it has none.
pub(crate) fn without_numbers(style_xml: &str) -> Option<String> {
    // The part for in-text citations stays: in many styles they consist of the number only.
    let citation = style_xml.find("<citation")?;
    let bibliography = citation + style_xml[citation..].find("</citation>")?;
    let mut out = String::with_capacity(style_xml.len());
    let in_macros = cut(&style_xml[..citation], &mut out);
    out.push_str(&style_xml[citation..bibliography]);
    let in_list = cut(&style_xml[bibliography..], &mut out);
    (in_macros || in_list).then_some(out)
}

/// Copies `xml` to `out` with an empty text where it writes the number. Returns whether there was one.
fn cut(xml: &str, out: &mut String) -> bool {
    let mut rest = xml;
    let mut found = false;
    let mut after_number = false;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let (tag, after) = rest.split_at(tag_len(rest));
        rest = after;
        let name = tag[1..].split_whitespace().next().unwrap_or_default();
        if matches!(name, "text" | "number" | "label") && extract_attr(tag, "variable") == Some("citation-number") {
            (found, after_number) = (true, true);
            // A group with nothing in it is an error for one of the formatters.
            out.push_str(r#"<text value=""/>"#);
            if !tag.ends_with("/>") {
                let close = format!("</{name}>");
                rest = rest.split_once(&close).map_or(rest, |(_, after)| after);
            }
            continue;
        }
        if name == "bibliography" {
            // It sets the number apart from the text. Without the number, that would be the authors.
            let align = extract_attr(tag, "second-field-align").unwrap_or_default();
            let tag = tag.replace(&format!(" second-field-align=\"{align}\""), "");
            out.push_str(&tag.replace(&format!(" second-field-align='{align}'"), ""));
        } else if after_number {
            // The next part can bring the space or the dot after the number.
            out.push_str(&with_attr(tag, "prefix", |prefix| prefix.trim_start_matches(['.', ' ', '\u{a0}'])));
        } else {
            out.push_str(tag);
        }
        after_number = false;
    }
    out.push_str(rest);
    found
}

/// How long the tag or comment is that `xml` starts with.
fn tag_len(xml: &str) -> usize {
    if xml.starts_with("<!--") {
        return xml.find("-->").map_or(xml.len(), |end| end + 3);
    }
    let mut quote = None;
    for (at, c) in xml.char_indices() {
        match (quote, c) {
            (None, '>') => return at + 1,
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), _) if open == c => quote = None,
            _ => {}
        }
    }
    xml.len()
}

/// `tag` with another value for the attribute `name`, if it has it.
fn with_attr(tag: &str, name: &str, change: impl Fn(&str) -> &str) -> String {
    for quote in ['"', '\''] {
        let start = format!(" {name}={quote}");
        if let Some((before, rest)) = tag.split_once(&start)
            && let Some((value, after)) = rest.split_once(quote)
        {
            return format!("{before}{start}{}{quote}{after}", change(value));
        }
    }
    tag.to_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{CiteOutputFormat, CiteRuntime, CiteRuntimeEngine};

    fn style(macros: &str, list: &str) -> String {
        format!(
            r#"<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0">
  <info><title>Test</title><id>http://example.org/test</id><updated>2020-01-01T00:00:00+00:00</updated></info>
  {macros}
  <citation><layout prefix="[" suffix="]"><text variable="citation-number"/></layout></citation>
  <bibliography second-field-align="flush"><layout>{list}</layout></bibliography>
</style>"#
        )
    }

    #[test]
    fn only_the_number_is_cut_out() {
        for (xml, without) in [
            (r#"a<number variable="citation-number"/>b"#, r#"a<text value=""/>b"#),
            (r#"<text variable="citation-number" suffix=">"></text>b"#, r#"<text value=""/>b"#),
            // A comment can hold anything, also half a tag.
            (r#"<!-- <' --><text variable="citation-number"/>b"#, r#"<!-- <' --><text value=""/>b"#),
        ] {
            let mut out = String::new();
            assert!(cut(xml, &mut out), "{xml}");
            assert_eq!(out, without);
        }
    }

    #[test]
    fn copied_references_have_no_number() {
        let runtime = CiteRuntime::new();
        let items = [json!({"key": "ONE", "itemType": "book", "title": "First"}), json!({"key": "TWO", "itemType": "book", "title": "Second"})];
        let title = r#"<text variable="title"/>"#;
        let spaced = r#"<text prefix=". " variable="title"/>"#;
        let number = r#"<text variable="citation-number" prefix="[" suffix="]"/>"#;
        let styles = [
            style("", &format!("{number}{title}")),
            style("", &format!("<!-- it's 1 > 0 -->\n<number variable='citation-number'></number>\n{spaced}")),
            style("", &format!(r#"<group suffix=" ">{number}</group>{title}"#)),
            style(&format!(r#"<macro name="n">{number}</macro>"#), &format!(r#"<text macro="n"/>{title}"#)),
        ];
        for style in &styles {
            for format in [CiteOutputFormat::Text, CiteOutputFormat::Html] {
                let run = |numbers| runtime.format_references(CiteRuntimeEngine::CiteprocRs, style, &items, format, numbers).unwrap();
                let (with, without) = (run(true), run(false));
                assert!(with.bibliography.contains('1') && with.bibliography.contains('2'), "{with:?}");
                assert!(!without.bibliography.contains(['1', '2', '[', '.']), "{without:?}");
                assert!(without.bibliography.contains("First") && without.bibliography.contains("Second"), "{without:?}");
                if format == CiteOutputFormat::Text {
                    assert!(without.bibliography.starts_with("First"), "{without:?}");
                }
            }
            assert!(without_numbers(style).is_some_and(|style| style.contains(r#"<citation><layout prefix="[" suffix="]"><text variable="citation-number"/>"#)));
        }
        assert_eq!(without_numbers(&style("", title)), None, "a style without numbers stays as it is");
    }
}
