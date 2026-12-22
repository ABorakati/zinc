//! What the code that reads and updates citations in documents needs from a citation engine:
//! the [`CiteFormatter`] interface with its plain request and response types. `zn-cite-runtime`
//! implements it and `zn-doc-cite` calls it, so neither has to build the other.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a document needs to know about its style before it is formatted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocStyle {
    /// `"note"` or `"in-text"`.
    pub class: String,
    pub title: String,
}

/// Format the citations (and, when asked, the reference list) of one document.
#[derive(Debug)]
pub struct FormatRequest<'a> {
    /// Which document this is; with the style, locale and output format it names the engine's
    /// session.
    pub session: &'a str,
    /// A style id, or raw CSL XML.
    pub style_id: &'a str,
    /// `None`: the style's default locale.
    pub locale: Option<&'a str>,
    pub format: CiteOutputFormat,
    pub engine: CiteRuntimeEngine,
    /// Library items (Zotero or CSL-JSON) the clusters cite.
    pub items: &'a [Value],
    /// Every citation of the document, in order.
    pub clusters: &'a [CiteCluster],
    pub bibliography: bool,
}

#[derive(Debug, Default)]
pub struct Formatted {
    /// Each cluster's text, in order.
    pub citations: Vec<String>,
    /// The reference list as one text, when requested.
    pub bibliography: Option<String>,
    /// The reference list entry by entry, when requested and the engine reports entries.
    pub entries: Vec<String>,
}

/// A citation engine as documents see it.
pub trait CiteFormatter {
    /// Class and title of a style, resolved the way formatting resolves it.
    fn doc_style(&self, style_id: &str, locale: Option<&str>) -> Result<DocStyle>;

    fn format_clusters(&self, request: &FormatRequest<'_>) -> Result<Formatted>;
}

/// Which citation formatting backend to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CiteRuntimeEngine {
    /// Optional `citeproc-js` runtime: a persistent Static Hermes (`zinc-citeproc-worker`)
    /// sidecar process on desktop or the page's JS engine in the browser (when `citeproc-web.js`
    /// is loaded).
    CiteprocJs,
    /// Pure-Rust Hayagriva CSL processor (`zn-cite`).
    Hayagriva,
    /// Pure-Rust port of `citeproc-js` (`citeproc-rs`), built into native and `wasm32` (default).
    #[default]
    CiteprocRs,
}

/// Output representation for formatted citations and bibliographies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CiteOutputFormat {
    #[default]
    Text,
    Html,
}

impl CiteOutputFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Html => "html",
        }
    }
}

/// One cited item inside a cluster (CSL citation-item fields).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CiteClusterItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(default, rename = "suppress-author", skip_serializing_if = "is_false")]
    pub suppress_author: bool,
    #[serde(default, rename = "author-only", skip_serializing_if = "is_false")]
    pub author_only: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A citation cluster (one Word citation field).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiteCluster {
    /// Stable citation id (Zotero's `citationID`).
    pub id: String,
    pub items: Vec<CiteClusterItem>,
    /// Footnote number for note styles; `None` numbers the citeable clusters 1, 2, 3, ... as
    /// `CiteRuntime::format_document` does. Ignored by in-text styles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_index: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unsorted: bool,
}

impl CiteCluster {
    /// A cluster of plain item ids (no locators).
    pub fn from_ids(id: impl Into<String>, item_ids: &[String]) -> Self {
        Self {
            id: id.into(),
            items: item_ids
                .iter()
                .map(|i| CiteClusterItem {
                    id: i.clone(),
                    ..Default::default()
                })
                .collect(),
            note_index: None,
            unsorted: false,
        }
    }
}

/// Strip simple inline/block HTML tags and decode common HTML entities for `CiteOutputFormat::Text`.
pub fn html_to_plain_text(html: &str) -> String {
    decode_html_entities(&strip_html_tags(html, false))
        .trim()
        .to_owned()
}

/// Strips HTML tags. A `</div>` adds a space before the next text (Vancouver `1.` + text); with
/// `defer_div_space` that space is skipped when the text already starts with whitespace or
/// nothing follows, otherwise it is added at once, as `html_to_plain_text` always did.
pub fn strip_html_tags(html: &str, defer_div_space: bool) -> String {
    let mut stripped = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut pending_space = false;

    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                // Add a space between adjacent margin/inline divs (e.g., Vancouver `1.` + text).
                if tag_buf.starts_with("/div")
                    && !stripped.is_empty()
                    && !stripped.ends_with(' ')
                    && !stripped.ends_with('\n')
                {
                    if defer_div_space {
                        pending_space = true;
                    } else {
                        stripped.push(' ');
                    }
                }
            }
            _ if in_tag => tag_buf.push(ch),
            _ => {
                if pending_space && !ch.is_whitespace() {
                    stripped.push(' ');
                }
                pending_space = false;
                stripped.push(ch);
            }
        }
    }
    stripped
}

/// Single-pass HTML entity decoder supporting named entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`,
/// `&apos;`, `&nbsp;`, `&ndash;`, `&mdash;`), decimal `&#...;`, and hex `&#x...;` / `&#X...;`.
///
/// Decodes in a single forward pass so `&amp;lt;` decodes to `&lt;` (never double-decoded to `<`).
pub fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            if semi > 0 && semi <= 16 {
                let entity = &after_amp[..semi];
                if !entity.contains('&') {
                    let decoded = match entity {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        "nbsp" => Some(' '),
                        "ndash" => Some('\u{2013}'),
                        "mdash" => Some('\u{2014}'),
                        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                            u32::from_str_radix(&entity[2..], 16)
                                .ok()
                                .and_then(char::from_u32)
                        }
                        _ if entity.starts_with('#') => {
                            entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                        }
                        _ => None,
                    };
                    if let Some(ch) = decoded {
                        out.push(ch);
                        rest = &after_amp[semi + 1..];
                        continue;
                    }
                }
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_plain_text_decodes_hex_decimal_and_named_entities_in_single_pass() {
        // Hex apostrophe emitted by HtmlWriter
        assert_eq!(html_to_plain_text("<i>O&#x27;Connor</i>"), "O'Connor");
        assert_eq!(html_to_plain_text("O&#X27;Connor"), "O'Connor");
        // No double-decoding of escaped entities
        assert_eq!(html_to_plain_text("&amp;lt;tag&amp;gt;"), "&lt;tag&gt;");
        assert_eq!(html_to_plain_text("&amp;amp;"), "&amp;");
        // Decimal, hex Unicode, and named entities
        assert_eq!(
            html_to_plain_text(
                "pp. 10&ndash;20 &mdash; &#8220;Quote&#x201D; &amp; &#39;ok&#39;&nbsp;end"
            ),
            "pp. 10\u{2013}20 \u{2014} \u{201C}Quote\u{201D} & 'ok' end"
        );
        // Bare ampersand before a real entity and unknown/invalid entities preserved safely
        assert_eq!(
            html_to_plain_text("A & B &lt; C &unknown; &#999999999;"),
            "A & B < C &unknown; &#999999999;"
        );
    }
}
