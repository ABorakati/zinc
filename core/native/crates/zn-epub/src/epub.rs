// SPDX-License-Identifier: Apache-2.0
// Clean-room EPUB 2 & EPUB 3 parser, TOC extractor (Nav XHTML + NCX),
// safe archive resource lookup, and chapter XHTML sanitizer/renderer.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::EpubError;
use crate::snapshot::{
    push_css, push_end_tag, push_text, escape_html_text,
    HtmlAttribute, HtmlToken, decode_html_entities, escape_html_attr, extract_url_scheme,
    insert_after_html_open_tag, insert_before_head_close_tag, is_drop_subtree_tag,
    is_drop_tag_only, is_event_handler_attr, is_safe_url, sanitize_css_text, serialize_start_tag,
    tokenize_html,
};
use crate::zip::{ZipArchive, ZipLimits, normalize_zip_path, resolve_zip_relative_path};

/// Default strict Content-Security-Policy injected into standalone rendered EPUB chapters.
pub const EPUB_CHAPTER_CSP: &str = "default-src 'none'; img-src data: blob:; style-src 'unsafe-inline' data: blob:; font-src data: blob:; media-src data: blob:;";

const DEFAULT_CHAPTER_CSS: &str = r#"
:root {
  color-scheme: light;
}
html, body {
  margin: 0;
  padding: 0;
}
body {
  box-sizing: border-box;
  max-width: 72ch;
  margin: 0 auto;
  padding: 2rem 1.75rem 4rem;
  line-height: 1.7;
  overflow-wrap: break-word;
  word-wrap: break-word;
}
img, svg, video, figure {
  max-width: 100%;
  height: auto;
}
pre, code {
  overflow-x: auto;
  max-width: 100%;
}
table {
  max-width: 100%;
  border-collapse: collapse;
}
mark[data-zinc-find="1"] {
  background: #fde68a;
  color: #1f1b16;
  border-radius: 2px;
  padding: 0 1px;
}
mark[data-zinc-find-active="1"] {
  background: #f59e0b;
  color: #141413;
  outline: 2px solid #d97706;
}
"#;

/// Bibliographic metadata extracted from the OPF `<metadata>` element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubMetadata {
    pub title: String,
    pub creators: Vec<String>,
    pub language: Option<String>,
    pub identifier: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
}

/// An entry in the OPF `<manifest>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubManifestItem {
    pub id: String,
    /// Archive-normalized path relative to the ZIP root.
    pub href: String,
    /// Original `href` attribute as declared in the OPF manifest.
    pub raw_href: String,
    pub media_type: String,
    pub properties: Vec<String>,
}

/// A linear/non-linear reading-order entry in the OPF `<spine>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubSpineItem {
    pub index: usize,
    pub idref: String,
    pub linear: bool,
    pub href: String,
    pub media_type: String,
    pub title: Option<String>,
}

/// A nested Table of Contents node extracted from EPUB 3 Nav XHTML or EPUB 2 NCX.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubTocEntry {
    pub label: String,
    /// Normalized archive path of the target document, or `None` for heading-only nodes.
    pub href: Option<String>,
    /// Optional `#fragment` identifier without the leading `#`.
    pub fragment: Option<String>,
    /// Index in `book.spine`, or `None` if not present in the spine.
    pub spine_index: Option<usize>,
    pub children: Vec<EpubTocEntry>,
}

/// Page progression direction declared on the OPF `<spine>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageProgressionDirection {
    Ltr,
    Rtl,
    Default,
}

/// Serializable book summary (everything except the underlying ZIP byte buffer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpubSummary {
    pub opf_path: String,
    pub version: String,
    pub metadata: EpubMetadata,
    pub manifest: BTreeMap<String, EpubManifestItem>,
    pub spine: Vec<EpubSpineItem>,
    pub toc: Vec<EpubTocEntry>,
    pub cover_href: Option<String>,
    pub page_progression_direction: PageProgressionDirection,
}

/// Options for [`EpubBook::render_chapter`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderChapterOptions {
    /// Optional extra CSS appended to `<head>` (e.g. reader theme / font size).
    pub theme_css: Option<String>,
    /// Override the default [`EPUB_CHAPTER_CSP`] meta tag.
    pub csp: Option<String>,
}

/// A self-contained sanitized HTML document produced by [`EpubBook::render_chapter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedEpubChapter {
    pub html: String,
    pub title: String,
    pub spine_index: usize,
    pub href: String,
    pub resolved_assets: Vec<String>,
}

/// Deepest element nesting kept by [`parse_xml_document`]. The walkers over the tree (and its
/// `drop`) recurse, so a hostile book could otherwise overflow the stack and end the process.
const MAX_XML_DEPTH: usize = 256;

/// Sanitized inner chapter body produced by [`EpubBook::sanitize_chapter_body`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedChapterBody {
    pub body_html: String,
    pub title: String,
    pub spine_index: usize,
    pub href: String,
}

/// Parsed EPUB 2 or EPUB 3 book backed by an in-memory [`ZipArchive`].
#[derive(Debug, Clone)]
pub struct EpubBook {
    archive: ZipArchive,
    pub opf_path: String,
    pub version: String,
    pub metadata: EpubMetadata,
    pub manifest: BTreeMap<String, EpubManifestItem>,
    pub spine: Vec<EpubSpineItem>,
    pub toc: Vec<EpubTocEntry>,
    pub cover_href: Option<String>,
    pub page_progression_direction: PageProgressionDirection,
    manifest_by_path: HashMap<String, EpubManifestItem>,
    spine_index_by_href: HashMap<String, usize>,
}

// ---------------------------------------------------------------------------
// Minimal Clean-Room XML/XHTML Tree Builder (for container.xml, OPF, NCX, Nav)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct XmlElement {
    local_name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
}

#[derive(Debug)]
enum XmlNode {
    Element(XmlElement),
    Text(String),
}

fn is_html_void_tag(local_name: &str) -> bool {
    matches!(
        local_name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn local_tag_name(tag: &str) -> String {
    match tag.find(':') {
        Some(idx) => tag[idx + 1..].to_ascii_lowercase(),
        None => tag.to_ascii_lowercase(),
    }
}

fn parse_xml_document(xml: &str, html_void_aware: bool) -> XmlElement {
    let tokens = tokenize_html(xml);
    let mut stack: Vec<XmlElement> = vec![XmlElement {
        local_name: "#document".to_owned(),
        attrs: Vec::new(),
        children: Vec::new(),
    }];

    for token in tokens {
        match token {
            HtmlToken::Text(raw) => {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(XmlNode::Text(decode_html_entities(&raw)));
                }
            }
            HtmlToken::Cdata(raw) => {
                let inner = raw
                    .strip_prefix("<![CDATA[")
                    .unwrap_or(&raw);
                let inner = inner.strip_suffix("]]>").unwrap_or(inner);
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(XmlNode::Text(inner.to_owned()));
                }
            }
            HtmlToken::StartTag {
                name,
                attrs,
                self_closing,
                ..
            } => {
                let local = local_tag_name(&name);
                // Past the depth limit an element is kept without children: what it holds
                // becomes its parent's.
                let is_void = self_closing
                    || (html_void_aware && is_html_void_tag(&local))
                    || stack.len() > MAX_XML_DEPTH;
                let el = XmlElement {
                    local_name: local,
                    attrs: attrs.into_iter().map(|a| (a.name, a.value)).collect(),
                    children: Vec::new(),
                };
                if is_void {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(XmlNode::Element(el));
                    }
                } else {
                    stack.push(el);
                }
            }
            HtmlToken::EndTag { name, .. } => {
                let target = local_tag_name(&name);
                if let Some(match_idx) = stack
                    .iter()
                    .enumerate()
                    .skip(1)
                    .rev()
                    .find(|(_, el)| el.local_name == target)
                    .map(|(i, _)| i)
                {
                    while stack.len() > match_idx {
                        if let Some(finished) = stack.pop()
                            && let Some(parent) = stack.last_mut() {
                                parent.children.push(XmlNode::Element(finished));
                            }
                    }
                }
            }
            HtmlToken::Comment(_) | HtmlToken::Doctype(_) | HtmlToken::Pi(_) => {}
        }
    }

    while stack.len() > 1 {
        if let Some(finished) = stack.pop()
            && let Some(parent) = stack.last_mut() {
                parent.children.push(XmlNode::Element(finished));
            }
    }

    stack.pop().unwrap_or(XmlElement {
        local_name: "#document".to_owned(),
        attrs: Vec::new(),
        children: Vec::new(),
    })
}

fn get_attr<'a>(el: &'a XmlElement, name: &str) -> Option<&'a str> {
    if let Some((_, v)) = el.attrs.iter().find(|(k, _)| k == name) {
        return Some(v.as_str());
    }
    if let Some((_, v)) = el.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
        return Some(v.as_str());
    }
    // Match namespace-prefixed attributes by local name (e.g. `epub:type` -> `type`).
    for (k, v) in &el.attrs {
        if let Some(colon) = k.find(':')
            && k[colon + 1..].eq_ignore_ascii_case(name) {
                return Some(v.as_str());
            }
    }
    None
}

fn element_children(el: &XmlElement) -> impl Iterator<Item = &XmlElement> {
    el.children.iter().filter_map(|node| match node {
        XmlNode::Element(child) => Some(child),
        XmlNode::Text(_) => None,
    })
}

fn find_first<'a>(el: &'a XmlElement, local_name: &str) -> Option<&'a XmlElement> {
    for child in element_children(el) {
        if child.local_name.eq_ignore_ascii_case(local_name) {
            return Some(child);
        }
        if let Some(found) = find_first(child, local_name) {
            return Some(found);
        }
    }
    None
}

fn find_all<'a>(el: &'a XmlElement, local_name: &str, out: &mut Vec<&'a XmlElement>) {
    for child in element_children(el) {
        if child.local_name.eq_ignore_ascii_case(local_name) {
            out.push(child);
        }
        find_all(child, local_name, out);
    }
}

fn collect_text_raw(el: &XmlElement, out: &mut String) {
    for node in &el.children {
        match node {
            XmlNode::Text(s) => out.push_str(s),
            XmlNode::Element(child) => collect_text_raw(child, out),
        }
    }
}

fn text_content(el: &XmlElement) -> String {
    let mut raw = String::new();
    collect_text_raw(el, &mut raw);
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------
// URI, MIME, and Base64 Utilities
// ---------------------------------------------------------------------------

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn percent_decode_uri(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                decoded.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn split_href(raw_href: &str) -> (String, Option<String>) {
    let trimmed = raw_href.trim();
    let (without_hash, fragment) = match trimmed.split_once('#') {
        Some((before, frag)) => {
            let dec_frag = percent_decode_uri(frag);
            (
                before,
                if dec_frag.is_empty() {
                    None
                } else {
                    Some(dec_frag)
                },
            )
        }
        None => (trimmed, None),
    };
    let path_only = match without_hash.split_once('?') {
        Some((before, _)) => before,
        None => without_hash,
    };
    (percent_decode_uri(path_only), fragment)
}

fn resolve_optional_href(base_path: &str, raw_href: &str) -> (Option<String>, Option<String>) {
    let (path_part, fragment) = split_href(raw_href);
    if path_part.is_empty() {
        let base = if base_path.is_empty() {
            None
        } else {
            Some(base_path.to_owned())
        };
        return (base, fragment);
    }
    if extract_url_scheme(&path_part).is_some() {
        return (None, fragment);
    }
    match resolve_zip_relative_path(base_path, &path_part) {
        Ok(resolved) => (Some(resolved), fragment),
        Err(_) => (None, fragment),
    }
}

/// Guesses a MIME type from an archive path extension.
pub fn guess_mime_type_for_path(path: &str) -> &'static str {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("css") => "text/css",
        Some("xhtml") => "application/xhtml+xml",
        Some("html" | "htm") => "text/html",
        Some("xml" | "opf" | "ncx") => "application/xml",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("ogg") => "audio/ogg",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = u32::from(rem[0]) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

// ---------------------------------------------------------------------------
// TOC Parsing (EPUB 3 Nav XHTML & EPUB 2 NCX)
// ---------------------------------------------------------------------------

fn parse_nav_list(
    ol: &XmlElement,
    nav_path: &str,
    spine_index_by_href: &HashMap<String, usize>,
) -> Vec<EpubTocEntry> {
    let mut items = Vec::new();
    for li in element_children(ol) {
        if li.local_name != "li" {
            continue;
        }
        let mut label = String::new();
        let mut href: Option<String> = None;
        let mut fragment: Option<String> = None;
        let mut nested_ol: Option<&XmlElement> = None;

        for child in element_children(li) {
            if child.local_name == "a" && label.is_empty() {
                label = text_content(child);
                if let Some(raw_href) = get_attr(child, "href") {
                    let (h, f) = resolve_optional_href(nav_path, raw_href);
                    href = h;
                    fragment = f;
                }
            } else if child.local_name == "span" && label.is_empty() {
                label = text_content(child);
            } else if child.local_name == "ol" && nested_ol.is_none() {
                nested_ol = Some(child);
            }
        }

        let children = nested_ol
            .map(|sub| parse_nav_list(sub, nav_path, spine_index_by_href))
            .unwrap_or_default();
        let spine_index = href
            .as_deref()
            .and_then(|h| spine_index_by_href.get(h).copied());

        if !label.is_empty() || !children.is_empty() {
            let final_label = if !label.is_empty() {
                label
            } else {
                href.clone()
                    .unwrap_or_else(|| "Untitled section".to_owned())
            };
            items.push(EpubTocEntry {
                label: final_label,
                href,
                fragment,
                spine_index,
                children,
            });
        }
    }
    items
}

fn parse_epub3_nav_toc(
    nav_xhtml: &str,
    nav_path: &str,
    spine_index_by_href: &HashMap<String, usize>,
) -> Vec<EpubTocEntry> {
    let doc = parse_xml_document(nav_xhtml, true);
    let mut navs = Vec::new();
    find_all(&doc, "nav", &mut navs);
    if navs.is_empty() {
        return Vec::new();
    }

    // Prefer `<nav epub:type="toc">` or `<nav role="doc-toc">`, falling back to first `<nav>`.
    let toc_nav = navs
        .iter()
        .copied()
        .find(|n| {
            let epub_type = get_attr(n, "epub:type")
                .or_else(|| get_attr(n, "type"))
                .unwrap_or("");
            let role = get_attr(n, "role").unwrap_or("");
            let has_toc_word = epub_type
                .split_whitespace()
                .any(|w| w.eq_ignore_ascii_case("toc"));
            has_toc_word || role.trim().eq_ignore_ascii_case("doc-toc")
        })
        .unwrap_or(navs[0]);

    let Some(ol) = find_first(toc_nav, "ol") else {
        return Vec::new();
    };
    parse_nav_list(ol, nav_path, spine_index_by_href)
}

fn parse_ncx_nav_points(
    container: &XmlElement,
    ncx_path: &str,
    spine_index_by_href: &HashMap<String, usize>,
) -> Vec<EpubTocEntry> {
    let mut items = Vec::new();
    for child in element_children(container) {
        if child.local_name != "navpoint" {
            continue;
        }
        let label = find_first(child, "navlabel")
            .and_then(|l| find_first(l, "text"))
            .map(text_content)
            .unwrap_or_default();

        let raw_src = element_children(child)
            .find(|c| c.local_name == "content")
            .and_then(|c| get_attr(c, "src"));
        let (href, fragment) = match raw_src {
            Some(src) => resolve_optional_href(ncx_path, src),
            None => (None, None),
        };
        let spine_index = href
            .as_deref()
            .and_then(|h| spine_index_by_href.get(h).copied());

        let children = parse_ncx_nav_points(child, ncx_path, spine_index_by_href);
        if !label.is_empty() || !children.is_empty() {
            let final_label = if !label.is_empty() {
                label
            } else {
                href.clone()
                    .unwrap_or_else(|| "Untitled section".to_owned())
            };
            items.push(EpubTocEntry {
                label: final_label,
                href,
                fragment,
                spine_index,
                children,
            });
        }
    }
    items
}

fn parse_epub2_ncx_toc(
    ncx_xml: &str,
    ncx_path: &str,
    spine_index_by_href: &HashMap<String, usize>,
) -> Vec<EpubTocEntry> {
    let doc = parse_xml_document(ncx_xml, false);
    let Some(nav_map) = find_first(&doc, "navmap") else {
        return Vec::new();
    };
    parse_ncx_nav_points(nav_map, ncx_path, spine_index_by_href)
}

fn backfill_spine_titles(toc_items: &[EpubTocEntry], spine: &mut [EpubSpineItem]) {
    for item in toc_items {
        if let Some(idx) = item.spine_index
            && let Some(slot) = spine.get_mut(idx)
                && slot.title.is_none() {
                    slot.title = Some(item.label.clone());
                }
        if !item.children.is_empty() {
            backfill_spine_titles(&item.children, spine);
        }
    }
}

// ---------------------------------------------------------------------------
// EPUB Parser Entry Points
// ---------------------------------------------------------------------------

/// Parses an EPUB 2 or EPUB 3 archive from raw bytes using default [`ZipLimits`].
pub fn parse_epub(bytes: impl Into<Vec<u8>>) -> Result<EpubBook, EpubError> {
    parse_epub_with_limits(bytes, ZipLimits::default())
}

/// Parses an EPUB 2 or EPUB 3 archive from raw bytes with explicit [`ZipLimits`].
pub fn parse_epub_with_limits(
    bytes: impl Into<Vec<u8>>,
    limits: ZipLimits,
) -> Result<EpubBook, EpubError> {
    let archive = ZipArchive::from_bytes_with_limits(bytes, limits)?;
    parse_epub_from_archive(archive)
}

/// Parses an EPUB 2 or EPUB 3 book from an already-opened [`ZipArchive`].
pub fn parse_epub_from_archive(archive: ZipArchive) -> Result<EpubBook, EpubError> {
    // 1. Locate OPF package document from META-INF/container.xml
    let container_xml = archive
        .read_text_case_insensitive("META-INF/container.xml")
        .map_err(|_| EpubError::Epub("Invalid EPUB: missing META-INF/container.xml".to_owned()))?;
    let container_doc = parse_xml_document(&container_xml, false);
    let mut rootfiles = Vec::new();
    find_all(&container_doc, "rootfile", &mut rootfiles);

    let rootfile = rootfiles
        .iter()
        .copied()
        .find(|rf| {
            get_attr(rf, "media-type")
                .is_some_and(|mt| mt.trim().eq_ignore_ascii_case("application/oebps-package+xml"))
        })
        .or_else(|| rootfiles.first().copied());

    let raw_opf_path = rootfile
        .and_then(|rf| get_attr(rf, "full-path"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            EpubError::Epub(
                "Invalid EPUB: META-INF/container.xml has no rootfile full-path".to_owned(),
            )
        })?;

    let opf_path = normalize_zip_path(&percent_decode_uri(raw_opf_path))?;
    let opf_xml = archive.read_text_case_insensitive(&opf_path).map_err(|_| {
        EpubError::Epub(format!(
            "Invalid EPUB: OPF package document not found at \"{opf_path}\""
        ))
    })?;

    // 2. Parse OPF package document
    let opf_doc = parse_xml_document(&opf_xml, false);
    let pkg_el = find_first(&opf_doc, "package").unwrap_or(&opf_doc);
    let version = get_attr(pkg_el, "version")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("2.0")
        .to_owned();

    // Metadata
    let metadata_el = find_first(pkg_el, "metadata");
    let title = metadata_el
        .and_then(|m| find_first(m, "title"))
        .map(text_content)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Untitled Book".to_owned());

    let mut creator_els = Vec::new();
    if let Some(m) = metadata_el {
        find_all(m, "creator", &mut creator_els);
    }
    let creators: Vec<String> = creator_els
        .into_iter()
        .map(text_content)
        .filter(|c| !c.is_empty())
        .collect();

    let language = metadata_el
        .and_then(|m| find_first(m, "language"))
        .map(text_content)
        .filter(|s| !s.is_empty());
    let identifier = metadata_el
        .and_then(|m| find_first(m, "identifier"))
        .map(text_content)
        .filter(|s| !s.is_empty());
    let publisher = metadata_el
        .and_then(|m| find_first(m, "publisher"))
        .map(text_content)
        .filter(|s| !s.is_empty());
    let description = metadata_el
        .and_then(|m| find_first(m, "description"))
        .map(text_content)
        .filter(|s| !s.is_empty());

    let metadata = EpubMetadata {
        title,
        creators,
        language,
        identifier,
        publisher,
        description,
    };

    // Optional EPUB 2 cover `<meta name="cover" content="cover-id"/>`
    let mut meta_cover_id: Option<String> = None;
    if let Some(m) = metadata_el {
        let mut metas = Vec::new();
        find_all(m, "meta", &mut metas);
        for meta_el in metas {
            if get_attr(meta_el, "name")
                .is_some_and(|n| n.trim().eq_ignore_ascii_case("cover"))
                && let Some(content) = get_attr(meta_el, "content")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    meta_cover_id = Some(content.to_owned());
                }
        }
    }

    // Manifest
    let manifest_el = find_first(pkg_el, "manifest")
        .ok_or_else(|| EpubError::Epub("Invalid EPUB: OPF package is missing <manifest>".to_owned()))?;
    let mut manifest_item_els = Vec::new();
    find_all(manifest_el, "item", &mut manifest_item_els);

    let mut manifest: BTreeMap<String, EpubManifestItem> = BTreeMap::new();
    let mut manifest_by_path: HashMap<String, EpubManifestItem> = HashMap::new();
    let mut nav_item: Option<EpubManifestItem> = None;
    let mut ncx_item: Option<EpubManifestItem> = None;
    let mut cover_href: Option<String> = None;

    for item_el in manifest_item_els {
        let Some(id) = get_attr(item_el, "id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(raw_href) = get_attr(item_el, "href")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let media_type = get_attr(item_el, "media-type")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        let (path_part, _) = split_href(raw_href);
        if path_part.is_empty() {
            continue;
        }
        let href = resolve_zip_relative_path(&opf_path, &path_part)?;
        let properties: Vec<String> = get_attr(item_el, "properties")
            .unwrap_or("")
            .split_whitespace()
            .map(|p| p.to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect();

        let item = EpubManifestItem {
            id: id.to_owned(),
            href: href.clone(),
            raw_href: raw_href.to_owned(),
            media_type: media_type.clone(),
            properties: properties.clone(),
        };

        if properties.iter().any(|p| p == "nav") && nav_item.is_none() {
            nav_item = Some(item.clone());
        }
        if media_type == "application/x-dtbncx+xml" && ncx_item.is_none() {
            ncx_item = Some(item.clone());
        }
        if properties.iter().any(|p| p == "cover-image") && cover_href.is_none() {
            cover_href = Some(href.clone());
        }

        manifest_by_path.insert(href, item.clone());
        manifest.insert(id.to_owned(), item);
    }

    if cover_href.is_none()
        && let Some(ref cid) = meta_cover_id {
            cover_href = manifest.get(cid).map(|item| item.href.clone());
        }

    // Spine
    let spine_el = find_first(pkg_el, "spine")
        .ok_or_else(|| EpubError::Epub("Invalid EPUB: OPF package is missing <spine>".to_owned()))?;
    if let Some(toc_ncx_id) = get_attr(spine_el, "toc")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(item) = manifest.get(toc_ncx_id) {
            ncx_item = Some(item.clone());
        }

    let page_progression_direction = match get_attr(spine_el, "page-progression-direction")
        .unwrap_or("default")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "ltr" => PageProgressionDirection::Ltr,
        "rtl" => PageProgressionDirection::Rtl,
        _ => PageProgressionDirection::Default,
    };

    let mut itemref_els = Vec::new();
    find_all(spine_el, "itemref", &mut itemref_els);

    let mut spine: Vec<EpubSpineItem> = Vec::new();
    let mut spine_index_by_href: HashMap<String, usize> = HashMap::new();

    for ref_el in itemref_els {
        let Some(idref) = get_attr(ref_el, "idref")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(manifest_item) = manifest.get(idref) else {
            continue;
        };
        let linear = !get_attr(ref_el, "linear")
            .unwrap_or("yes")
            .trim()
            .eq_ignore_ascii_case("no");
        let index = spine.len();
        spine.push(EpubSpineItem {
            index,
            idref: idref.to_owned(),
            linear,
            href: manifest_item.href.clone(),
            media_type: manifest_item.media_type.clone(),
            title: None,
        });
        spine_index_by_href
            .entry(manifest_item.href.clone())
            .or_insert(index);
    }

    if spine.is_empty() {
        return Err(EpubError::Epub(
            "Invalid EPUB: <spine> contains no readable chapters".to_owned(),
        ));
    }

    // 3. Parse Table of Contents (EPUB 3 Nav first, then EPUB 2 NCX, then spine fallback)
    let mut toc: Vec<EpubTocEntry> = Vec::new();
    if let Some(ref nav) = nav_item
        && let Ok(nav_html) = archive.read_text_case_insensitive(&nav.href) {
            toc = parse_epub3_nav_toc(&nav_html, &nav.href, &spine_index_by_href);
        }
    if toc.is_empty()
        && let Some(ref ncx) = ncx_item
            && let Ok(ncx_xml) = archive.read_text_case_insensitive(&ncx.href) {
                toc = parse_epub2_ncx_toc(&ncx_xml, &ncx.href, &spine_index_by_href);
            }
    if toc.is_empty() {
        toc = spine
            .iter()
            .enumerate()
            .map(|(idx, s)| EpubTocEntry {
                label: format!("Chapter {}", idx + 1),
                href: Some(s.href.clone()),
                fragment: None,
                spine_index: Some(idx),
                children: Vec::new(),
            })
            .collect();
    }

    backfill_spine_titles(&toc, &mut spine);

    Ok(EpubBook {
        archive,
        opf_path,
        version,
        metadata,
        manifest,
        spine,
        toc,
        cover_href,
        page_progression_direction,
        manifest_by_path,
        spine_index_by_href,
    })
}

// ---------------------------------------------------------------------------
// EpubBook Methods & Chapter Sanitizer / Renderer
// ---------------------------------------------------------------------------

impl EpubBook {
    /// Returns a reference to the underlying [`ZipArchive`].
    pub fn archive(&self) -> &ZipArchive {
        &self.archive
    }

    /// Returns a serializable summary (metadata, manifest, spine, TOC, cover, direction).
    pub fn summary(&self) -> EpubSummary {
        EpubSummary {
            opf_path: self.opf_path.clone(),
            version: self.version.clone(),
            metadata: self.metadata.clone(),
            manifest: self.manifest.clone(),
            spine: self.spine.clone(),
            toc: self.toc.clone(),
            cover_href: self.cover_href.clone(),
            page_progression_direction: self.page_progression_direction,
        }
    }

    /// Safely checks whether a normalized resource path exists in the EPUB archive.
    pub fn has_resource(&self, path: &str) -> bool {
        self.archive
            .resolve_case_insensitive(path)
            .ok()
            .flatten()
            .is_some()
    }

    /// Safely reads a resource from the EPUB archive, rejecting traversal/absolute paths.
    pub fn read_resource(&self, path: &str) -> Result<Vec<u8>, EpubError> {
        self.archive.read_bytes_case_insensitive(path)
    }

    /// Safely reads a resource and returns `(bytes, mime_type)`.
    pub fn read_resource_with_mime(&self, path: &str) -> Result<(Vec<u8>, String), EpubError> {
        let normalized = normalize_zip_path(path)?;
        let bytes = self.archive.read_bytes_case_insensitive(&normalized)?;
        let mime = self.guess_mime_type(&normalized);
        Ok((bytes, mime))
    }

    /// Guesses the MIME type of an archive path using the OPF manifest first, then extension.
    pub fn guess_mime_type(&self, path: &str) -> String {
        if let Some(item) = self.manifest_by_path.get(path)
            && !item.media_type.is_empty() {
                return item.media_type.clone();
            }
        guess_mime_type_for_path(path).to_owned()
    }

    /// Looks up the spine index matching `href` (ignoring any `#fragment` or `?query`).
    pub fn find_spine_index(&self, href: &str) -> Option<usize> {
        let (path_part, _) = split_href(href);
        let normalized = normalize_zip_path(&path_part).ok()?;
        self.spine_index_by_href.get(&normalized).copied()
    }

    /// Renders an EPUB chapter into a self-contained, sanitized HTML5 document
    /// with embedded `data:` URIs for images, stylesheets, and fonts, strict CSP,
    /// and internal link annotations (`data-zinc-epub-href` / `data-zinc-epub-fragment`).
    pub fn render_chapter(
        &self,
        spine_index: usize,
        options: &RenderChapterOptions,
    ) -> Result<RenderedEpubChapter, EpubError> {
        let spine_item = self
            .spine
            .get(spine_index)
            .ok_or(EpubError::ChapterOutOfBounds(spine_index))?;
        let chapter_path = spine_item.href.clone();
        let raw_html = self.archive.read_text_case_insensitive(&chapter_path)?;

        let mut asset_cache: HashMap<String, String> = HashMap::new();
        let mut resolved_assets: Vec<String> = Vec::new();

        let tokens = tokenize_html(&raw_html);
        let csp = options.csp.as_deref().unwrap_or(EPUB_CHAPTER_CSP);
        let csp_meta_tag = format!(
            "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
            escape_html_attr(csp)
        );
        let reader_style_tag = format!(
            "<style data-zinc-epub-base=\"1\">{DEFAULT_CHAPTER_CSS}\n{}</style>",
            options.theme_css.as_deref().unwrap_or("")
        );

        let mut out = String::with_capacity(raw_html.len() + 512);
        let mut drop_tag_name: Option<String> = None;
        let mut drop_depth = 0usize;
        let mut in_style = false;
        let mut in_title = false;
        let mut title_buffer = String::new();
        let mut doc_title: Option<String> = None;
        let mut csp_injected = false;
        let mut has_html = false;
        let mut has_head = false;

        for token in tokens {
            if let Some(ref dropping) = drop_tag_name {
                match &token {
                    HtmlToken::StartTag {
                        lower_name,
                        self_closing,
                        ..
                    } if lower_name == dropping && !self_closing => {
                        drop_depth += 1;
                    }
                    HtmlToken::EndTag { lower_name, .. } if lower_name == dropping => {
                        drop_depth = drop_depth.saturating_sub(1);
                        if drop_depth == 0 {
                            drop_tag_name = None;
                        }
                    }
                    _ => {}
                }
                continue;
            }

            match token {
                HtmlToken::Pi(_) => {
                    // Strip `<?xml version="1.0"?>` for clean HTML5 rendering.
                }
                HtmlToken::Doctype(_) => {
                    out.push_str("<!DOCTYPE html>");
                }
                // Comments go: a browser ends `<!-->` and `--!>` earlier than the tokenizer
                // does, which would turn their text into markup.
                HtmlToken::Comment(_) => {}
                HtmlToken::Cdata(raw) => {
                    let inner = raw.strip_prefix("<![CDATA[").unwrap_or(&raw);
                    let inner = inner.strip_suffix("]]>").unwrap_or(inner);
                    if in_style {
                        let rewritten = self.resolve_css_asset_urls_data(
                            inner,
                            &chapter_path,
                            &mut asset_cache,
                            &mut resolved_assets,
                            &mut HashSet::new(),
                        );
                        push_css(&mut out, &rewritten);
                    } else {
                        // CDATA content is text, never markup.
                        out.push_str(&escape_html_text(inner));
                    }
                }
                HtmlToken::Text(raw) => {
                    if in_title {
                        title_buffer.push_str(&raw);
                        push_text(&mut out, &raw);
                    } else if in_style {
                        let rewritten = self.resolve_css_asset_urls_data(
                            &raw,
                            &chapter_path,
                            &mut asset_cache,
                            &mut resolved_assets,
                            &mut HashSet::new(),
                        );
                        push_css(&mut out, &rewritten);
                    } else {
                        push_text(&mut out, &raw);
                    }
                }
                HtmlToken::EndTag {
                    name, lower_name, ..
                } => {
                    if is_drop_subtree_tag(&lower_name) || is_drop_tag_only(&lower_name) {
                        continue;
                    }
                    if lower_name == "style" {
                        in_style = false;
                    } else if lower_name == "title" {
                        in_title = false;
                        let t = decode_html_entities(&title_buffer).trim().to_owned();
                        if !t.is_empty() && doc_title.is_none() {
                            doc_title = Some(t);
                        }
                    } else if lower_name == "head" {
                        out.push('\n');
                        out.push_str(&reader_style_tag);
                    }
                    push_end_tag(&mut out, &name);
                }
                HtmlToken::StartTag {
                    name,
                    lower_name,
                    attrs,
                    self_closing,
                    ..
                } => {
                    if is_drop_subtree_tag(&lower_name) {
                        if !self_closing {
                            drop_tag_name = Some(lower_name);
                            drop_depth = 1;
                        }
                        continue;
                    }
                    if is_drop_tag_only(&lower_name) {
                        continue;
                    }
                    if lower_name == "meta" && is_dangerous_meta_tag(&attrs) {
                        continue;
                    }

                    let is_link_tag = lower_name == "link";
                    let is_anchor_tag = lower_name == "a" || lower_name == "area";
                    let is_svg_img_or_use = lower_name == "image" || lower_name == "use";
                    let mut clean_attrs: Vec<HtmlAttribute> = Vec::with_capacity(attrs.len() + 2);

                    for attr in attrs {
                        let lower_attr = attr.name.to_ascii_lowercase();
                        if is_event_handler_attr(&lower_attr) || lower_attr == "srcdoc" {
                            continue;
                        }
                        if lower_attr == "style" && attr.has_value {
                            let rewritten = self.resolve_css_asset_urls_data(
                                &attr.value,
                                &chapter_path,
                                &mut asset_cache,
                                &mut resolved_assets,
                                &mut HashSet::new(),
                            );
                            clean_attrs.push(HtmlAttribute {
                                name: attr.name,
                                value: rewritten,
                                has_value: true,
                            });
                            continue;
                        }
                        if lower_attr == "srcset" && attr.has_value {
                            let rewritten = self.rewrite_srcset_data(
                                &attr.value,
                                &chapter_path,
                                &mut asset_cache,
                                &mut resolved_assets,
                            );
                            if !rewritten.is_empty() {
                                clean_attrs.push(HtmlAttribute {
                                    name: attr.name,
                                    value: rewritten,
                                    has_value: true,
                                });
                            }
                            continue;
                        }
                        if is_anchor_tag && lower_attr == "href" && attr.has_value {
                            let raw_href = attr.value.trim();
                            if !is_safe_url(raw_href, &lower_name, "href") {
                                continue;
                            }
                            if is_external_nav_url(raw_href) {
                                clean_attrs.push(HtmlAttribute {
                                    name: "href".to_owned(),
                                    value: raw_href.to_owned(),
                                    has_value: true,
                                });
                                clean_attrs.push(HtmlAttribute {
                                    name: "target".to_owned(),
                                    value: "_blank".to_owned(),
                                    has_value: true,
                                });
                                clean_attrs.push(HtmlAttribute {
                                    name: "rel".to_owned(),
                                    value: "noopener noreferrer".to_owned(),
                                    has_value: true,
                                });
                                continue;
                            }
                            if let Some(frag_raw) = raw_href.strip_prefix('#') {
                                let frag = percent_decode_uri(frag_raw);
                                clean_attrs.push(HtmlAttribute {
                                    name: "href".to_owned(),
                                    value: raw_href.to_owned(),
                                    has_value: true,
                                });
                                if !frag.is_empty() {
                                    clean_attrs.push(HtmlAttribute {
                                        name: "data-zinc-epub-href".to_owned(),
                                        value: chapter_path.clone(),
                                        has_value: true,
                                    });
                                    clean_attrs.push(HtmlAttribute {
                                        name: "data-zinc-epub-fragment".to_owned(),
                                        value: frag,
                                        has_value: true,
                                    });
                                }
                                continue;
                            }
                            let (resolved_href, resolved_frag) =
                                resolve_optional_href(&chapter_path, raw_href);
                            if let Some(target_href) = resolved_href {
                                clean_attrs.push(HtmlAttribute {
                                    name: "href".to_owned(),
                                    value: match &resolved_frag {
                                        Some(f) => format!("#{f}"),
                                        None => "#zinc-epub-nav".to_owned(),
                                    },
                                    has_value: true,
                                });
                                clean_attrs.push(HtmlAttribute {
                                    name: "data-zinc-epub-href".to_owned(),
                                    value: target_href,
                                    has_value: true,
                                });
                                if let Some(f) = resolved_frag {
                                    clean_attrs.push(HtmlAttribute {
                                        name: "data-zinc-epub-fragment".to_owned(),
                                        value: f,
                                        has_value: true,
                                    });
                                }
                            }
                            continue;
                        }

                        if attr.has_value
                            && ((is_link_tag && lower_attr == "href")
                                || (is_svg_img_or_use
                                    && (lower_attr == "href" || lower_attr == "xlink:href"))
                                || (!is_anchor_tag
                                    && !is_link_tag
                                    && is_resource_url_attr(&lower_attr)
                                    && lower_attr != "href"))
                        {
                            let raw_ref = attr.value.trim();
                            if extract_url_scheme(raw_ref).is_some() {
                                if is_safe_url(raw_ref, &lower_name, &lower_attr) {
                                    clean_attrs.push(attr);
                                }
                                continue;
                            }
                            if raw_ref.starts_with('#') {
                                clean_attrs.push(attr);
                                continue;
                            }
                            if let Some(data_url) = self.resolve_archive_asset_data_url(
                                &chapter_path,
                                raw_ref,
                                &mut asset_cache,
                                &mut resolved_assets,
                                &mut HashSet::new(),
                            ) {
                                clean_attrs.push(HtmlAttribute {
                                    name: attr.name,
                                    value: data_url,
                                    has_value: true,
                                });
                            }
                            continue;
                        }

                        if (lower_attr == "action" || lower_attr == "formaction")
                            && attr.has_value
                            && !is_safe_url(&attr.value, &lower_name, &lower_attr)
                        {
                            continue;
                        }

                        clean_attrs.push(attr);
                    }

                    if lower_name == "html" {
                        has_html = true;
                    }

                    // Expand self-closing non-void XHTML elements (e.g. `<a id="p1" />`)
                    // so HTML5 parsing never swallows following content.
                    let is_void = is_html_void_tag(&lower_name);
                    if self_closing && !is_void {
                        out.push_str(&serialize_start_tag(&name, &clean_attrs, false));
                        out.push_str("</");
                        out.push_str(&name);
                        out.push('>');
                        continue;
                    }

                    if lower_name == "style" {
                        in_style = true;
                    }
                    if lower_name == "title" {
                        in_title = true;
                        title_buffer.clear();
                    }

                    out.push_str(&serialize_start_tag(
                        &name,
                        &clean_attrs,
                        self_closing && is_void,
                    ));

                    if lower_name == "head" {
                        has_head = true;
                        if !csp_injected {
                            out.push('\n');
                            out.push_str(&csp_meta_tag);
                            csp_injected = true;
                        }
                    }
                }
            }
        }

        let html = if !csp_injected {
            let head_block = format!("<head>\n{csp_meta_tag}\n{reader_style_tag}\n</head>");
            if has_html {
                insert_after_html_open_tag(&out, &head_block)
                    .unwrap_or_else(|| format!("{head_block}\n{out}"))
            } else {
                format!("<!DOCTYPE html>\n<html>\n{head_block}\n<body>\n{out}\n</body>\n</html>")
            }
        } else if !has_head {
            insert_before_head_close_tag(&out, &format!("\n{reader_style_tag}\n")).unwrap_or(out)
        } else {
            out
        };

        let title = spine_item
            .title
            .clone()
            .or(doc_title)
            .unwrap_or_else(|| format!("Chapter {}", spine_index + 1));

        Ok(RenderedEpubChapter {
            html,
            title,
            spine_index,
            href: chapter_path,
            resolved_assets,
        })
    }

    /// Sanitizes a chapter's `<body>` inner HTML for embedding inside an outer reader shell
    /// (such as Desktop Zinc's Quiet Paper `/reader/epub` view).
    ///
    /// - Strips `<script>`, `<iframe>`, `<object>`, `<embed>`, `<applet>`, `<base>`,
    ///   `<meta http-equiv="refresh|content-security-policy|set-cookie">`, all `on*`
    ///   event handlers, `srcdoc`, unsafe `javascript:`/`vbscript:`/`data:text/html` URLs,
    ///   and CSS `expression()` / dangerous `url(...)`.
    /// - Rewrites relative archive references via `rewrite_ref(resolved_archive_path, fragment, is_anchor)`.
    pub fn sanitize_chapter_body<F>(
        &self,
        spine_index: usize,
        rewrite_ref: F,
    ) -> Result<SanitizedChapterBody, EpubError>
    where
        F: Fn(&str, Option<&str>, bool) -> Option<String>,
    {
        let spine_item = self
            .spine
            .get(spine_index)
            .ok_or(EpubError::ChapterOutOfBounds(spine_index))?;
        let chapter_path = spine_item.href.clone();
        let raw_html = self.archive.read_text_case_insensitive(&chapter_path)?;

        let tokens = tokenize_html(&raw_html);
        let has_body = tokens.iter().any(|t| {
            matches!(
                t,
                HtmlToken::StartTag { lower_name, .. } if lower_name == "body"
            )
        });

        let mut out = String::with_capacity(raw_html.len());
        let mut in_body = !has_body;
        let mut drop_tag_name: Option<String> = None;
        let mut drop_depth = 0usize;
        let mut in_style = false;

        // Track heading/title text for fallback chapter title if spine has none.
        let mut capture_tag: Option<&'static str> = None;
        let mut h1_buf = String::new();
        let mut h2_buf = String::new();
        let mut title_buf = String::new();
        let mut first_h1: Option<String> = None;
        let mut first_h2: Option<String> = None;
        let mut first_title: Option<String> = None;

        for token in tokens {
            if let Some(ref dropping) = drop_tag_name {
                match &token {
                    HtmlToken::StartTag {
                        lower_name,
                        self_closing,
                        ..
                    } if lower_name == dropping && !self_closing => {
                        drop_depth += 1;
                    }
                    HtmlToken::EndTag { lower_name, .. } if lower_name == dropping => {
                        drop_depth = drop_depth.saturating_sub(1);
                        if drop_depth == 0 {
                            drop_tag_name = None;
                        }
                    }
                    _ => {}
                }
                continue;
            }

            // Capture `<title>` even outside `<body>`.
            if !in_body {
                match &token {
                    HtmlToken::StartTag {
                        lower_name,
                        self_closing,
                        ..
                    } => {
                        if lower_name == "body" && !self_closing {
                            in_body = true;
                        } else if lower_name == "title" && !self_closing && first_title.is_none() {
                            capture_tag = Some("title");
                            title_buf.clear();
                        }
                    }
                    HtmlToken::Text(t) if capture_tag == Some("title") => {
                        title_buf.push_str(t);
                    }
                    HtmlToken::EndTag { lower_name, .. }
                        if lower_name == "title" && capture_tag == Some("title") =>
                    {
                        capture_tag = None;
                        let clean = decode_html_entities(&title_buf)
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !clean.is_empty() {
                            first_title = Some(clean);
                        }
                    }
                    _ => {}
                }
                continue;
            }

            match token {
                // Comments go for the same reason as in `render_chapter`.
                HtmlToken::Pi(_) | HtmlToken::Doctype(_) | HtmlToken::Comment(_) => {}
                HtmlToken::Cdata(raw) => {
                    let inner = raw.strip_prefix("<![CDATA[").unwrap_or(&raw);
                    let inner = inner.strip_suffix("]]>").unwrap_or(inner);
                    if in_style {
                        push_css(
                            &mut out,
                            &rewrite_css_urls_with(inner, &chapter_path, &rewrite_ref),
                        );
                    } else {
                        out.push_str(&escape_html_text(inner));
                    }
                }
                HtmlToken::Text(raw) => {
                    match capture_tag {
                        Some("h1") => h1_buf.push_str(&raw),
                        Some("h2") => h2_buf.push_str(&raw),
                        Some("title") => title_buf.push_str(&raw),
                        _ => {}
                    }
                    if in_style {
                        push_css(
                            &mut out,
                            &rewrite_css_urls_with(&raw, &chapter_path, &rewrite_ref),
                        );
                    } else {
                        push_text(&mut out, &raw);
                    }
                }
                HtmlToken::EndTag {
                    name, lower_name, ..
                } => {
                    if lower_name == "body" && has_body {
                        in_body = false;
                        continue;
                    }
                    if lower_name == "html" || lower_name == "head" {
                        continue;
                    }
                    if is_drop_subtree_tag(&lower_name) || is_drop_tag_only(&lower_name) {
                        continue;
                    }
                    if lower_name == "style" {
                        in_style = false;
                    }
                    if capture_tag == Some("h1") && lower_name == "h1" {
                        capture_tag = None;
                        let clean = decode_html_entities(&h1_buf)
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !clean.is_empty() && first_h1.is_none() {
                            first_h1 = Some(clean);
                        }
                    } else if capture_tag == Some("h2") && lower_name == "h2" {
                        capture_tag = None;
                        let clean = decode_html_entities(&h2_buf)
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !clean.is_empty() && first_h2.is_none() {
                            first_h2 = Some(clean);
                        }
                    }
                    push_end_tag(&mut out, &name);
                }
                HtmlToken::StartTag {
                    name,
                    lower_name,
                    attrs,
                    self_closing,
                    ..
                } => {
                    if lower_name == "html" || lower_name == "head" || lower_name == "body" {
                        continue;
                    }
                    if is_drop_subtree_tag(&lower_name) {
                        if !self_closing {
                            drop_tag_name = Some(lower_name);
                            drop_depth = 1;
                        }
                        continue;
                    }
                    if is_drop_tag_only(&lower_name) {
                        continue;
                    }
                    if lower_name == "meta" && is_dangerous_meta_tag(&attrs) {
                        continue;
                    }

                    let is_link_tag = lower_name == "link";
                    let is_anchor_tag = lower_name == "a" || lower_name == "area";
                    let is_svg_img_or_use = lower_name == "image" || lower_name == "use";
                    let mut clean_attrs: Vec<HtmlAttribute> = Vec::with_capacity(attrs.len() + 2);

                    for attr in attrs {
                        let lower_attr = attr.name.to_ascii_lowercase();
                        if is_event_handler_attr(&lower_attr) || lower_attr == "srcdoc" {
                            continue;
                        }
                        if lower_attr == "style" && attr.has_value {
                            clean_attrs.push(HtmlAttribute {
                                name: attr.name,
                                value: rewrite_css_urls_with(
                                    &attr.value,
                                    &chapter_path,
                                    &rewrite_ref,
                                ),
                                has_value: true,
                            });
                            continue;
                        }
                        if lower_attr == "srcset" && attr.has_value {
                            let rewritten =
                                rewrite_srcset_with(&attr.value, &chapter_path, &rewrite_ref);
                            if !rewritten.is_empty() {
                                clean_attrs.push(HtmlAttribute {
                                    name: attr.name,
                                    value: rewritten,
                                    has_value: true,
                                });
                            }
                            continue;
                        }
                        if is_anchor_tag && lower_attr == "href" && attr.has_value {
                            let raw_href = attr.value.trim();
                            if !is_safe_url(raw_href, &lower_name, "href") {
                                continue;
                            }
                            if is_external_nav_url(raw_href) {
                                clean_attrs.push(HtmlAttribute {
                                    name: "href".to_owned(),
                                    value: raw_href.to_owned(),
                                    has_value: true,
                                });
                                clean_attrs.push(HtmlAttribute {
                                    name: "target".to_owned(),
                                    value: "_blank".to_owned(),
                                    has_value: true,
                                });
                                clean_attrs.push(HtmlAttribute {
                                    name: "rel".to_owned(),
                                    value: "noopener noreferrer".to_owned(),
                                    has_value: true,
                                });
                                continue;
                            }
                            if raw_href.starts_with('#') {
                                clean_attrs.push(HtmlAttribute {
                                    name: "href".to_owned(),
                                    value: raw_href.to_owned(),
                                    has_value: true,
                                });
                                continue;
                            }
                            let (resolved_href, resolved_frag) =
                                resolve_optional_href(&chapter_path, raw_href);
                            if let Some(target_href) = resolved_href
                                && let Some(rewritten) =
                                    rewrite_ref(&target_href, resolved_frag.as_deref(), true)
                                {
                                    clean_attrs.push(HtmlAttribute {
                                        name: "href".to_owned(),
                                        value: rewritten,
                                        has_value: true,
                                    });
                                }
                            continue;
                        }

                        if attr.has_value
                            && ((is_link_tag && lower_attr == "href")
                                || (is_svg_img_or_use
                                    && (lower_attr == "href" || lower_attr == "xlink:href"))
                                || (!is_anchor_tag
                                    && !is_link_tag
                                    && is_resource_url_attr(&lower_attr)
                                    && lower_attr != "href"))
                        {
                            let raw_ref = attr.value.trim();
                            if extract_url_scheme(raw_ref).is_some() {
                                if is_safe_url(raw_ref, &lower_name, &lower_attr) {
                                    clean_attrs.push(attr);
                                }
                                continue;
                            }
                            if raw_ref.starts_with('#') {
                                clean_attrs.push(attr);
                                continue;
                            }
                            let (resolved_href, resolved_frag) =
                                resolve_optional_href(&chapter_path, raw_ref);
                            if let Some(target_href) = resolved_href
                                && let Some(rewritten) =
                                    rewrite_ref(&target_href, resolved_frag.as_deref(), false)
                                {
                                    clean_attrs.push(HtmlAttribute {
                                        name: attr.name,
                                        value: rewritten,
                                        has_value: true,
                                    });
                                }
                            continue;
                        }

                        if (lower_attr == "action" || lower_attr == "formaction")
                            && attr.has_value
                            && !is_safe_url(&attr.value, &lower_name, &lower_attr)
                        {
                            continue;
                        }

                        clean_attrs.push(attr);
                    }

                    let is_void = is_html_void_tag(&lower_name);
                    if self_closing && !is_void {
                        out.push_str(&serialize_start_tag(&name, &clean_attrs, false));
                        out.push_str("</");
                        out.push_str(&name);
                        out.push('>');
                        continue;
                    }

                    if lower_name == "style" {
                        in_style = true;
                    } else if lower_name == "h1" && first_h1.is_none() && capture_tag.is_none() {
                        capture_tag = Some("h1");
                        h1_buf.clear();
                    } else if lower_name == "h2" && first_h2.is_none() && capture_tag.is_none() {
                        capture_tag = Some("h2");
                        h2_buf.clear();
                    }

                    out.push_str(&serialize_start_tag(
                        &name,
                        &clean_attrs,
                        self_closing && is_void,
                    ));
                }
            }
        }

        let title = spine_item
            .title
            .clone()
            .or_else(|| first_h1.filter(|t| t.len() <= 120))
            .or_else(|| first_h2.filter(|t| t.len() <= 120))
            .or_else(|| first_title.filter(|t| t.len() <= 120))
            .unwrap_or_else(|| format!("Chapter {}", spine_index + 1));

        Ok(SanitizedChapterBody {
            body_html: out,
            title,
            spine_index,
            href: chapter_path,
        })
    }

    fn resolve_archive_asset_data_url(
        &self,
        base_path: &str,
        raw_ref: &str,
        asset_cache: &mut HashMap<String, String>,
        resolved_assets: &mut Vec<String>,
        visited_css: &mut HashSet<String>,
    ) -> Option<String> {
        let (path_part, _) = split_href(raw_ref);
        if path_part.is_empty() || extract_url_scheme(&path_part).is_some() {
            return None;
        }
        let resolved_path = resolve_zip_relative_path(base_path, &path_part).ok()?;
        if let Some(cached) = asset_cache.get(&resolved_path) {
            return Some(cached.clone());
        }
        let mut data = self.archive.read_bytes_case_insensitive(&resolved_path).ok()?;
        let mime_type = self.guess_mime_type(&resolved_path);

        if mime_type == "text/css" && visited_css.insert(resolved_path.clone()) {
            let css_text = String::from_utf8_lossy(&data);
            let rewritten_css = self.resolve_css_asset_urls_data(
                &css_text,
                &resolved_path,
                asset_cache,
                resolved_assets,
                visited_css,
            );
            data = rewritten_css.into_bytes();
        }

        let data_url = format!("data:{mime_type};base64,{}", encode_base64(&data));
        asset_cache.insert(resolved_path.clone(), data_url.clone());
        resolved_assets.push(resolved_path);
        Some(data_url)
    }

    fn resolve_css_asset_urls_data(
        &self,
        css_text: &str,
        css_path: &str,
        asset_cache: &mut HashMap<String, String>,
        resolved_assets: &mut Vec<String>,
        visited_css: &mut HashSet<String>,
    ) -> String {
        let clean_css = sanitize_css_text(css_text);
        rewrite_css_url_functions(&clean_css, |raw_url| {
            if raw_url.is_empty()
                || raw_url.starts_with('#')
                || is_passthrough_css_url(raw_url)
            {
                return None;
            }
            self.resolve_archive_asset_data_url(
                css_path,
                raw_url,
                asset_cache,
                resolved_assets,
                visited_css,
            )
        })
    }

    fn rewrite_srcset_data(
        &self,
        raw_srcset: &str,
        chapter_path: &str,
        asset_cache: &mut HashMap<String, String>,
        resolved_assets: &mut Vec<String>,
    ) -> String {
        let mut out_candidates: Vec<String> = Vec::new();
        for candidate in raw_srcset.split(',') {
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (url_part, descriptor) = match trimmed.find(char::is_whitespace) {
                Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
                None => (trimmed, ""),
            };
            if extract_url_scheme(url_part).is_some() {
                if is_safe_url(url_part, "img", "srcset") {
                    out_candidates.push(trimmed.to_owned());
                }
                continue;
            }
            if let Some(rewritten) = self.resolve_archive_asset_data_url(
                chapter_path,
                url_part,
                asset_cache,
                resolved_assets,
                &mut HashSet::new(),
            ) {
                out_candidates.push(format!("{rewritten}{descriptor}"));
            }
        }
        out_candidates.join(", ")
    }
}

fn is_resource_url_attr(lower_attr: &str) -> bool {
    matches!(lower_attr, "src" | "poster" | "xlink:href" | "href")
}

fn is_external_nav_url(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
}

fn is_passthrough_css_url(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.starts_with("data:")
        || lower.starts_with("blob:")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("about:")
}

fn is_dangerous_meta_tag(attrs: &[HtmlAttribute]) -> bool {
    attrs.iter().any(|a| {
        if !a.name.eq_ignore_ascii_case("http-equiv") {
            return false;
        }
        let equiv = decode_html_entities(&a.value).trim().to_ascii_lowercase();
        matches!(
            equiv.as_str(),
            "refresh"
                | "content-security-policy"
                | "content-security-policy-report-only"
                | "set-cookie"
        )
    })
}

fn rewrite_css_url_functions<F>(css: &str, mut rewrite: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        let rest = &css[i..];
        if rest.len() >= 4
            && rest.is_char_boundary(4)
            && rest[..4].eq_ignore_ascii_case("url(")
        {
            let prev_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'-'
                    || bytes[i - 1] == b'_');
            if !prev_ident {
                let mut j = i + 4;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                let (inner_start, inner_end, close_pos) =
                    if j < len && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let quote = bytes[j];
                        let val_start = j + 1;
                        let mut k = val_start;
                        while k < len && bytes[k] != quote {
                            k += 1;
                        }
                        let val_end = k;
                        if k < len && bytes[k] == quote {
                            k += 1;
                        }
                        while k < len && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        let end = if k < len && bytes[k] == b')' { k + 1 } else { k };
                        (val_start, val_end, end)
                    } else {
                        let val_start = j;
                        let mut k = j;
                        while k < len && bytes[k] != b')' {
                            k += 1;
                        }
                        let val_end = k;
                        let end = if k < len && bytes[k] == b')' { k + 1 } else { k };
                        (val_start, val_end, end)
                    };

                let raw_url = css[inner_start..inner_end].trim();
                if let Some(rewritten) = rewrite(raw_url) {
                    out.push_str("url(\"");
                    out.push_str(&rewritten);
                    out.push_str("\")");
                } else {
                    out.push_str(&css[i..close_pos]);
                }
                i = close_pos;
                continue;
            }
        }

        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn rewrite_css_urls_with<F>(css_text: &str, css_path: &str, rewrite_ref: &F) -> String
where
    F: Fn(&str, Option<&str>, bool) -> Option<String>,
{
    let clean_css = sanitize_css_text(css_text);
    rewrite_css_url_functions(&clean_css, |raw_url| {
        if raw_url.is_empty() || raw_url.starts_with('#') || is_passthrough_css_url(raw_url) {
            return None;
        }
        let (resolved_href, resolved_frag) = resolve_optional_href(css_path, raw_url);
        let target = resolved_href?;
        rewrite_ref(&target, resolved_frag.as_deref(), false)
    })
}

fn rewrite_srcset_with<F>(raw_srcset: &str, chapter_path: &str, rewrite_ref: &F) -> String
where
    F: Fn(&str, Option<&str>, bool) -> Option<String>,
{
    let mut out_candidates: Vec<String> = Vec::new();
    for candidate in raw_srcset.split(',') {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (url_part, descriptor) = match trimmed.find(char::is_whitespace) {
            Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
            None => (trimmed, ""),
        };
        if extract_url_scheme(url_part).is_some() {
            if is_safe_url(url_part, "img", "srcset") {
                out_candidates.push(trimmed.to_owned());
            }
            continue;
        }
        let (resolved_href, resolved_frag) = resolve_optional_href(chapter_path, url_part);
        if let Some(target) = resolved_href
            && let Some(rewritten) = rewrite_ref(&target, resolved_frag.as_deref(), false) {
                out_candidates.push(format!("{rewritten}{descriptor}"));
            }
    }
    out_candidates.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zip::test_zip::{TestZipEntry, build_zip};

    fn container_for(opf_path: &str) -> Vec<u8> {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="{opf_path}" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#
        )
        .into_bytes()
    }

    #[test]
    fn epub_rejects_missing_container_rootfile_opf_manifest_spine_and_traversal() {
        // Missing META-INF/container.xml
        let no_container = build_zip(&[TestZipEntry::stored("hello.txt", b"hi")]);
        assert!(matches!(
            parse_epub(no_container),
            Err(EpubError::Epub(msg)) if msg.contains("container.xml")
        ));

        // container.xml without rootfile full-path
        let empty_container = build_zip(&[TestZipEntry::stored(
            "META-INF/container.xml",
            b"<container><rootfiles><rootfile media-type=\"application/oebps-package+xml\"/></rootfiles></container>",
        )]);
        assert!(matches!(
            parse_epub(empty_container),
            Err(EpubError::Epub(msg)) if msg.contains("full-path")
        ));

        // container.xml with path traversal rootfile
        let traversal_opf = build_zip(&[TestZipEntry::stored(
            "META-INF/container.xml",
            &container_for("../../etc/passwd"),
        )]);
        assert!(matches!(
            parse_epub(traversal_opf),
            Err(EpubError::ZipPath(_))
        ));

        // container.xml with absolute rootfile
        let abs_opf = build_zip(&[TestZipEntry::stored(
            "META-INF/container.xml",
            &container_for("/etc/passwd"),
        )]);
        assert!(matches!(parse_epub(abs_opf), Err(EpubError::ZipPath(_))));

        // Missing OPF file referenced by container.xml
        let missing_opf = build_zip(&[TestZipEntry::stored(
            "META-INF/container.xml",
            &container_for("OEBPS/missing.opf"),
        )]);
        assert!(matches!(
            parse_epub(missing_opf),
            Err(EpubError::Epub(msg)) if msg.contains("OPF package document not found")
        ));

        // Missing <manifest>
        let no_manifest = build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("content.opf")),
            TestZipEntry::stored("content.opf", b"<package version=\"3.0\"><spine/></package>"),
        ]);
        assert!(matches!(
            parse_epub(no_manifest),
            Err(EpubError::Epub(msg)) if msg.contains("<manifest>")
        ));

        // Missing <spine>
        let no_spine = build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("content.opf")),
            TestZipEntry::stored(
                "content.opf",
                b"<package version=\"3.0\"><manifest><item id=\"c1\" href=\"c1.xhtml\" media-type=\"application/xhtml+xml\"/></manifest></package>",
            ),
        ]);
        assert!(matches!(
            parse_epub(no_spine),
            Err(EpubError::Epub(msg)) if msg.contains("<spine>")
        ));

        // Empty <spine> (only dangling idref not in manifest)
        let empty_spine = build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("content.opf")),
            TestZipEntry::stored(
                "content.opf",
                b"<package version=\"3.0\"><manifest><item id=\"c1\" href=\"c1.xhtml\" media-type=\"application/xhtml+xml\"/></manifest><spine><itemref idref=\"does-not-exist\"/></spine></package>",
            ),
        ]);
        assert!(matches!(
            parse_epub(empty_spine),
            Err(EpubError::Epub(msg)) if msg.contains("no readable chapters")
        ));

        // Manifest item with path traversal href
        let bad_manifest_href = build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("OEBPS/content.opf")),
            TestZipEntry::stored(
                "OEBPS/content.opf",
                b"<package version=\"3.0\"><manifest><item id=\"c1\" href=\"../../etc/passwd\" media-type=\"application/xhtml+xml\"/></manifest><spine><itemref idref=\"c1\"/></spine></package>",
            ),
        ]);
        assert!(matches!(
            parse_epub(bad_manifest_href),
            Err(EpubError::ZipPath(_))
        ));
    }

    #[test]
    fn epub_selects_oebps_rootfile_handles_percent_encoded_opf_and_multi_chapter_spine() {
        let container_xml = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="alt/other.xml" media-type="application/xml"/>
    <rootfile full-path="My%20Book/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

        let opf_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>   </dc:title>
    <dc:description><![CDATA[An exploration of <b>typography</b> &amp; craft.]]></dc:description>
  </metadata>
  <manifest>
    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch3" href="text/ch3.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch4" href="text/ch4.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine page-progression-direction="rtl">
    <itemref idref="ch3" linear="no"/>
    <itemref idref="missing-idref"/>
    <itemref idref="ch1"/>
    <itemref idref="ch4" linear="yes"/>
    <itemref idref="ch2" linear="NO"/>
  </spine>
</package>"#;

        let bytes = build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", container_xml),
            TestZipEntry::deflated("My Book/content.opf", opf_xml),
            TestZipEntry::deflated("My Book/text/ch1.xhtml", b"<html><body><h1>One</h1></body></html>"),
            TestZipEntry::deflated("My Book/text/ch2.xhtml", b"<html><body><h1>Two</h1></body></html>"),
            TestZipEntry::deflated("My Book/text/ch3.xhtml", b"<html><body><h1>Three</h1></body></html>"),
            TestZipEntry::deflated("My Book/text/ch4.xhtml", b"<html><body><h1>Four</h1></body></html>"),
        ]);

        let book = parse_epub(bytes).expect("parse percent-encoded OPF");
        assert_eq!(book.opf_path, "My Book/content.opf");
        assert_eq!(book.metadata.title, "Untitled Book");
        assert_eq!(
            book.metadata.description.as_deref(),
            Some("An exploration of <b>typography</b> &amp; craft.")
        );
        assert_eq!(book.page_progression_direction, PageProgressionDirection::Rtl);

        // Multi-chapter spine order preserved exactly, skipping dangling idref
        let hrefs: Vec<&str> = book.spine.iter().map(|s| s.href.as_str()).collect();
        assert_eq!(
            hrefs,
            vec![
                "My Book/text/ch3.xhtml",
                "My Book/text/ch1.xhtml",
                "My Book/text/ch4.xhtml",
                "My Book/text/ch2.xhtml",
            ]
        );
        assert_eq!(
            book.spine.iter().map(|s| s.linear).collect::<Vec<_>>(),
            vec![false, true, true, false]
        );
        assert_eq!(
            book.spine.iter().map(|s| s.index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );

        // No Nav or NCX -> synthesized spine fallback TOC
        assert_eq!(book.toc.len(), 4);
        assert_eq!(book.toc[0].label, "Chapter 1");
        assert_eq!(book.toc[3].label, "Chapter 4");
        assert_eq!(book.toc[2].spine_index, Some(2));

        // find_spine_index strips query & fragment and rejects traversal
        assert_eq!(book.find_spine_index("My%20Book/text/ch1.xhtml#top"), Some(1));
        assert_eq!(book.find_spine_index("My Book/text/ch2.xhtml?v=2#end"), Some(3));
        assert_eq!(book.find_spine_index("My Book/text/nope.xhtml"), None);
        assert_eq!(book.find_spine_index("../../etc/passwd"), None);

        // Out-of-bounds chapter errors
        assert!(matches!(
            book.render_chapter(4, &RenderChapterOptions::default()),
            Err(EpubError::ChapterOutOfBounds(4))
        ));
        assert!(matches!(
            book.sanitize_chapter_body(99, |_, _, _| None),
            Err(EpubError::ChapterOutOfBounds(99))
        ));

        // Summary serializes cleanly via serde_json
        let summary_json = serde_json::to_string(&book.summary()).expect("serialize summary");
        let roundtrip: EpubSummary = serde_json::from_str(&summary_json).expect("deserialize summary");
        assert_eq!(roundtrip.opf_path, "My Book/content.opf");
        assert_eq!(roundtrip.spine.len(), 4);
    }

    #[test]
    fn epub_toc_prefers_doc_toc_role_handles_span_headings_and_falls_back_to_ncx() {
        // Case 1: EPUB 3 Nav with role="doc-toc" and heading-only <span> parent
        let opf_nav = br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Nav Roles</dc:title></metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="c1"/></spine>
</package>"#;
        let nav_doc_toc = br#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
  <nav epub:type="page-list"><ol><li><a href="ch1.xhtml">Page 1</a></li></ol></nav>
  <nav role="doc-toc">
    <ol>
      <li>
        <span>Part I</span>
        <ol><li><a href="ch1.xhtml#p1">Chapter Alpha</a></li></ol>
      </li>
    </ol>
  </nav>
</body></html>"#;
        let ncx_xml = br#"<ncx><navMap><navPoint id="n1"><navLabel><text>NCX Entry</text></navLabel><content src="ch1.xhtml"/></navPoint></navMap></ncx>"#;

        let book1 = parse_epub(build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("content.opf")),
            TestZipEntry::deflated("content.opf", opf_nav),
            TestZipEntry::deflated("nav.xhtml", nav_doc_toc),
            TestZipEntry::deflated("toc.ncx", ncx_xml),
            TestZipEntry::deflated("ch1.xhtml", b"<html><body><h1 id=\"p1\">Alpha</h1></body></html>"),
        ]))
        .expect("parse EPUB 3 with role=doc-toc");

        assert_eq!(book1.toc.len(), 1);
        assert_eq!(book1.toc[0].label, "Part I");
        assert_eq!(book1.toc[0].href, None);
        assert_eq!(book1.toc[0].spine_index, None);
        assert_eq!(book1.toc[0].children.len(), 1);
        assert_eq!(book1.toc[0].children[0].label, "Chapter Alpha");
        assert_eq!(book1.toc[0].children[0].fragment.as_deref(), Some("p1"));
        // Backfilled spine title from nested TOC child
        assert_eq!(book1.spine[0].title.as_deref(), Some("Chapter Alpha"));

        // Case 2: Empty Nav falls back to NCX discovered by media-type (even without spine toc attr)
        let book2 = parse_epub(build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("content.opf")),
            TestZipEntry::deflated("content.opf", opf_nav),
            TestZipEntry::deflated("nav.xhtml", b"<html><body><nav epub:type=\"toc\"><ol></ol></nav></body></html>"),
            TestZipEntry::deflated("toc.ncx", ncx_xml),
            TestZipEntry::deflated("ch1.xhtml", b"<html><body><h1>Alpha</h1></body></html>"),
        ]))
        .expect("parse EPUB falling back to NCX");

        assert_eq!(book2.toc.len(), 1);
        assert_eq!(book2.toc[0].label, "NCX Entry");
        assert_eq!(book2.toc[0].spine_index, Some(0));
    }

    #[test]
    fn epub_preserves_utf8_non_ascii_metadata_toc_and_content() {
        let opf = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\">
  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">
    <dc:title>静かな紙 — Études &amp; العربية 📖</dc:title>
    <dc:creator>村上 春樹</dc:creator>
    <dc:creator>René Descartes</dc:creator>
    <dc:language>ja</dc:language>
    <dc:publisher>東京出版</dc:publisher>
  </metadata>
  <manifest>
    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>
    <item id=\"c1\" href=\"章/一.xhtml\" media-type=\"application/xhtml+xml\"/>
  </manifest>
  <spine><itemref idref=\"c1\"/></spine>
</package>"
            .as_bytes();
        let nav = "<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><nav epub:type=\"toc\"><ol><li><a href=\"章/一.xhtml\">第一章：序論</a></li></ol></nav></body></html>".as_bytes();
        let ch1 = "<html><head><title>序論</title></head><body><h1>第一章：序論</h1><p>Café naïve 日本語 مرحبا 🧪</p></body></html>".as_bytes();

        let book = parse_epub(build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("package.opf")),
            TestZipEntry::deflated("package.opf", opf),
            TestZipEntry::deflated("nav.xhtml", nav),
            TestZipEntry::deflated("章/一.xhtml", ch1),
        ]))
        .expect("parse UTF-8 EPUB");

        assert_eq!(book.metadata.title, "静かな紙 — Études & العربية 📖");
        assert_eq!(book.metadata.creators, vec!["村上 春樹", "René Descartes"]);
        assert_eq!(book.metadata.publisher.as_deref(), Some("東京出版"));
        assert_eq!(book.toc[0].label, "第一章：序論");
        assert_eq!(book.spine[0].href, "章/一.xhtml");

        let rendered = book
            .render_chapter(0, &RenderChapterOptions::default())
            .expect("render UTF-8 chapter");
        assert_eq!(rendered.title, "第一章：序論");
        assert!(rendered.html.contains("Café naïve 日本語 مرحبا 🧪"));
    }

    #[test]
    fn epub_render_chapter_resolves_nested_css_svg_srcset_links_and_blocks_cycles_and_xss() {
        let opf = br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Assets &amp; Security</dc:title></metadata>
  <manifest>
    <item id="css" href="styles/main.css" media-type="text/css"/>
    <item id="img1" href="images/fig1.png" media-type="image/png"/>
    <item id="img2" href="images/fig2.png" media-type="image/png"/>
    <item id="svg1" href="images/diagram.svg" media-type="image/svg+xml"/>
    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="ch1"/><itemref idref="ch2"/></spine>
</package>"#;

        // Cyclic self-reference inside CSS (`url(main.css)`) + relative image + dangerous CSS vectors
        let main_css = b"@import url('main.css');
body { background: url('../images/fig1.png'); width: expression(alert(1)); -moz-binding: url('xbl.xml'); }
.evil { background: url(javascript:alert(2)); }";

        let ch1 = br##"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:xlink="http://www.w3.org/1999/xlink">
<head>
  <title>Chapter Title From Head</title>
  <base href="https://evil.example/"/>
  <meta http-equiv="refresh" content="0;url=https://evil.example"/>
  <meta http-equiv="Content-Security-Policy" content="default-src *"/>
  <meta http-equiv="set-cookie" content="a=b"/>
  <link rel="stylesheet" href="../styles/main.css"/>
  <style><![CDATA[.inline { background: url("../images/fig2.png"); behavior: url(evil.htc); }]]></style>
</head>
<body onload="evil()">
  <iframe src="https://evil.example"><iframe>nested</iframe>dropped</iframe>
  <object data="evil.swf"><p>drop me</p></object>
  <embed src="evil.swf"/>
  <applet code="Evil.class">nope</applet>
  <form action="javascript:alert(1)"><button formaction="vbscript:x">Go</button></form>
  <div style="background-image: url(../images/fig1.png); width: expression(1+1)">Styled</div>
  <img srcset="../images/fig1.png 1x, ../images/fig2.png 2x, javascript:alert(3) 3x" alt="hi"/>
  <svg><image xlink:href="../images/diagram.svg"/></svg>
  <a href="#note-1">Footnote</a>
  <a href="https://example.org/ref">External</a>
  <a href="ch2.xhtml#sec2">Next</a>
  <a href="../../../etc/passwd">Traversal Link</a>
  <img src="../../../etc/passwd" alt="Traversal Img"/>
  <p id="note-1">Safe body paragraph.</p>
</body>
</html>"##;

        let book = parse_epub(build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("OEBPS/package.opf")),
            TestZipEntry::deflated("OEBPS/package.opf", opf),
            TestZipEntry::deflated("OEBPS/styles/main.css", main_css),
            TestZipEntry::stored("OEBPS/images/fig1.png", b"\x89PNG\r\n\x1a\nfig1"),
            TestZipEntry::stored("OEBPS/images/fig2.png", b"\x89PNG\r\n\x1a\nfig2"),
            TestZipEntry::deflated("OEBPS/images/diagram.svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
            TestZipEntry::deflated("OEBPS/text/ch1.xhtml", ch1),
            TestZipEntry::deflated("OEBPS/text/ch2.xhtml", b"<p>Bodyless chapter 2</p>"),
        ]))
        .expect("parse assets epub");

        // has_resource and MIME detection
        assert!(book.has_resource("OEBPS/images/fig1.png"));
        assert!(book.has_resource("oebps/images/FIG1.PNG"));
        assert!(!book.has_resource("../../etc/passwd"));
        assert!(!book.has_resource("OEBPS/images/missing.png"));
        assert_eq!(book.guess_mime_type("OEBPS/images/diagram.svg"), "image/svg+xml");
        assert_eq!(guess_mime_type_for_path("font.WOFF2"), "font/woff2");
        assert_eq!(guess_mime_type_for_path("track.mp3"), "audio/mpeg");
        assert_eq!(guess_mime_type_for_path("clip.webm"), "video/webm");
        assert_eq!(guess_mime_type_for_path("unknown.xyz"), "application/octet-stream");

        let opts = RenderChapterOptions {
            theme_css: Some("body { font-size: 18px; }".to_owned()),
            csp: Some("default-src 'none'; img-src data:;".to_owned()),
        };
        let rendered = book.render_chapter(0, &opts).expect("render ch1");
        assert!(rendered.html.contains("default-src 'none'; img-src data:;"));
        assert!(rendered.html.contains("font-size: 18px;"));

        // Nested assets resolved (stylesheet + fig1 + fig2 + diagram.svg) without infinite CSS loop
        assert!(rendered.resolved_assets.contains(&"OEBPS/styles/main.css".to_owned()));
        assert!(rendered.resolved_assets.contains(&"OEBPS/images/fig1.png".to_owned()));
        assert!(rendered.resolved_assets.contains(&"OEBPS/images/fig2.png".to_owned()));
        assert!(rendered.resolved_assets.contains(&"OEBPS/images/diagram.svg".to_owned()));
        assert!(rendered.html.contains("data:image/svg+xml;base64,"));

        // Links rewritten properly
        assert!(rendered.html.contains("href=\"#note-1\""));
        assert!(rendered.html.contains("data-zinc-epub-href=\"OEBPS/text/ch1.xhtml\""));
        assert!(rendered.html.contains("data-zinc-epub-fragment=\"note-1\""));
        assert!(rendered.html.contains("href=\"https://example.org/ref\" target=\"_blank\" rel=\"noopener noreferrer\""));
        assert!(rendered.html.contains("data-zinc-epub-href=\"OEBPS/text/ch2.xhtml\""));
        assert!(rendered.html.contains("Safe body paragraph."));

        // Traversal links/images and all XSS vectors stripped
        for forbidden in [
            "<iframe",
            "<object",
            "<embed",
            "<applet",
            "<base",
            "http-equiv=\"refresh\"",
            "set-cookie",
            "default-src *",
            "onload=",
            "javascript:",
            "vbscript:",
            "expression(",
            "-moz-binding",
            "behavior:",
            "etc/passwd",
            "drop me",
        ] {
            assert!(
                !rendered.html.to_ascii_lowercase().contains(forbidden),
                "forbidden {forbidden:?} survived render_chapter:\n{}",
                rendered.html
            );
        }

        // Chapter without <html>/<head> still gets strict CSP and base stylesheet wrapper
        let ch2_rendered = book
            .render_chapter(1, &RenderChapterOptions::default())
            .expect("render bodyless ch2");
        assert!(ch2_rendered.html.contains(EPUB_CHAPTER_CSP));
        assert!(ch2_rendered.html.contains("Bodyless chapter 2"));
    }

    #[test]
    fn epub_sanitized_chapters_cannot_turn_text_back_into_markup() {
        let opf = br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <manifest><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest>
  <spine><itemref idref="c1"/></spine>
</package>"#;
        let c1 = br##"<html><body>
<![CDATA[<script>cdata()</script>]]>
<!--><script>comment()</script>-->
<<base>script>joined()</script>
<svg><title><script>title()</script></title><style><img src=x onerror=style()></style></svg>
</p x="><script>end()</script>">
</body></html>"##;
        let book = parse_epub(build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("content.opf")),
            TestZipEntry::deflated("content.opf", opf),
            TestZipEntry::deflated("c1.xhtml", c1),
        ]))
        .expect("parse epub");

        let body = book
            .sanitize_chapter_body(0, |_, _, _| None)
            .expect("sanitize")
            .body_html;
        let rendered = book
            .render_chapter(0, &RenderChapterOptions::default())
            .expect("render")
            .html;
        for html in [&body, &rendered] {
            assert!(!html.contains("<script"), "{html}");
            assert!(!html.contains("<img"), "{html}");
            assert!(!html.contains("<!--"), "{html}");
            assert!(html.contains("&lt;script&gt;cdata()&lt;/script&gt;"), "{html}");
        }
    }

    #[test]
    fn a_deeply_nested_document_is_flattened_instead_of_overflowing_the_stack() {
        fn depth(el: &XmlElement) -> usize {
            1 + element_children(el).map(depth).max().unwrap_or(0)
        }
        let xml = format!("{}deep{}", "<a>".repeat(200_000), "</a>".repeat(200_000));
        let doc = parse_xml_document(&xml, false);
        // The `#document` root, the kept levels, and one childless element below them.
        assert!(depth(&doc) <= MAX_XML_DEPTH + 2, "{}", depth(&doc));
        assert_eq!(text_content(&doc), "deep");
    }

    #[test]
    fn epub_sanitize_chapter_body_extracts_body_rewrites_refs_and_resolves_fallback_titles() {
        let opf = br#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Body Sanitize</dc:title></metadata>
  <manifest>
    <item id="c1" href="text/c1.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="text/c2.xhtml" media-type="application/xhtml+xml"/>
    <item id="c3" href="text/c3.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="c1"/><itemref idref="c2"/><itemref idref="c3"/></spine>
</package>"#;

        let c1 = br##"<html><head><title>Head Title</title></head><body>
  <h1>  Heading &amp; One  </h1>
  <script>alert(1)</script>
  <a href="c2.xhtml#part2" onclick="x()">Go C2</a>
  <a href="https://example.com">Ext</a>
  <a href="#local">Local</a>
  <a href="javascript:alert(2)">Bad</a>
  <img src="../img/pic.png" srcset="../img/pic.png 1x, javascript:alert(3) 2x"/>
  <div style="background: url('../img/bg.png'); width: expression(1)">Box</div>
  <span id="self" />
</body></html>"##;
        let c2 = b"<html><head><title>Only Head Title</title></head><body><h2>Subheading Two</h2><p>Text</p></body></html>";
        let c3 = b"<p>Fragment without body tag</p>";

        let mut book = parse_epub(build_zip(&[
            TestZipEntry::stored("META-INF/container.xml", &container_for("OEBPS/content.opf")),
            TestZipEntry::deflated("OEBPS/content.opf", opf),
            TestZipEntry::deflated("OEBPS/text/c1.xhtml", c1),
            TestZipEntry::deflated("OEBPS/text/c2.xhtml", c2),
            TestZipEntry::deflated("OEBPS/text/c3.xhtml", c3),
        ]))
        .expect("parse epub");

        // Clear synthesized spine titles to exercise h1 -> h2 -> title -> Chapter N fallback chain
        for item in &mut book.spine {
            item.title = None;
        }

        let b1 = book
            .sanitize_chapter_body(0, |path, frag, is_anchor| {
                let kind = if is_anchor { "nav" } else { "asset" };
                Some(match frag {
                    Some(f) => format!("/{kind}/{path}#{f}"),
                    None => format!("/{kind}/{path}"),
                })
            })
            .expect("sanitize c1");
        assert_eq!(b1.title, "Heading & One");
        assert!(!b1.body_html.contains("<head"));
        assert!(!b1.body_html.contains("<body"));
        assert!(!b1.body_html.contains("<script"));
        assert!(!b1.body_html.contains("onclick"));
        assert!(!b1.body_html.contains("javascript:"));
        assert!(!b1.body_html.contains("expression("));
        assert!(b1.body_html.contains("href=\"/nav/OEBPS/text/c2.xhtml#part2\""));
        assert!(b1.body_html.contains("href=\"https://example.com\" target=\"_blank\" rel=\"noopener noreferrer\""));
        assert!(b1.body_html.contains("href=\"#local\""));
        assert!(b1.body_html.contains("src=\"/asset/OEBPS/img/pic.png\""));
        assert!(b1.body_html.contains("srcset=\"/asset/OEBPS/img/pic.png 1x\""));
        assert!(b1.body_html.contains("url(&quot;/asset/OEBPS/img/bg.png&quot;)"));
        assert!(b1.body_html.contains("<span id=\"self\"></span>"));

        let b2 = book.sanitize_chapter_body(1, |_, _, _| None).expect("sanitize c2");
        assert_eq!(b2.title, "Subheading Two");

        let b3 = book.sanitize_chapter_body(2, |_, _, _| None).expect("sanitize c3");
        assert_eq!(b3.title, "Chapter 3");
        assert!(b3.body_html.contains("Fragment without body tag"));
    }
}
