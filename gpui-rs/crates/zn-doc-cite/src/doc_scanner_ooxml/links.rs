//! Rich citations pasted into a document: links whose address carries a `#zn-cite:v1:` payload.
//!
//! Word processors keep such a link in different forms. In `.docx` it is a `<w:hyperlink>` with a
//! relationship (`r:id`) or a place in the document (`w:anchor`), or a `HYPERLINK` field. In `.odt`
//! it is `<text:a>`. Only the visible text of a link is ever rewritten. The address stays as it is,
//! and so does the look around the emphasis that the citation style decides (italic, bold, small
//! capitals, raised and lowered text).
//!
//! Links inside Zotero fields, Zinc content controls and tracked deletions are not read, so no
//! citation is found twice. A link with tracked deletions or anything but text inside, and a locked
//! field, counts for numbering but keeps its text.

use std::collections::{BTreeMap, HashMap};

use super::{
    InlineRunStyle, StyledTextSegment, ZN_BIBLIOGRAPHY_TAG, escape_xml_attr, escape_xml_text,
    extract_xml_attr, find_direct_child_element, find_matching_xml_element_end,
    find_odt_bookmark_end, html_to_ooxml_runs, parse_citeproc_html_segments, parse_xml_tag_at,
    rpr_inner_xml, sdt_tag_value, skip_xml_special,
};
use zn_cite_format::decode_html_entities;
use crate::universal_cite::{
    UniversalCiteItem, ZN_CITE_HREF_PREFIX, ZN_CITE_TAG_PREFIX, decode_zn_cite_href,
};

/// LibreOffice writes a link to a place in the document as a Word bookmark name: encoded, and cut
/// after this many characters.
const WORD_BOOKMARK_MAX: usize = 40;

/// Part of a document's text that a replacement goes over: `(start, end, new text)`.
pub(super) type Edit = (usize, usize, String);

/// What a citation link points at.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum LinkTarget {
    Items(Vec<UniversalCiteItem>),
    /// The address was cut when the document was saved. What is left can name another page or
    /// another work, so the citation is reported and never refreshed.
    Cut(String),
}

impl LinkTarget {
    fn read(address: &str) -> Option<Self> {
        let address = address.trim();
        let (before, fragment) = match address.rsplit_once('#') {
            Some((before, fragment)) => (Some(before), fragment),
            None => (None, address),
        };
        if let Some(payload) = libreoffice_payload(fragment) {
            let length = fragment.chars().count();
            let is_cut = match before {
                None => length >= WORD_BOOKMARK_MAX,
                // An `.odt` keeps places whole, unless it was made from a `.docx` with a cut one.
                Some("") => length == WORD_BOOKMARK_MAX,
                Some(_) => false,
            };
            if is_cut {
                return Some(Self::Cut(address.to_owned()));
            }
            return decode_zn_cite_href(&format!("{ZN_CITE_HREF_PREFIX}v1:{payload}"))
                .map(Self::Items);
        }
        decode_zn_cite_href(address).map(Self::Items)
    }
}

/// What follows `zn-cite:v1:` in an address where LibreOffice encoded the `:`. Links that come from
/// a Markdown note have a number before the version, `zn-cite:123456:v1:`.
fn libreoffice_payload(fragment: &str) -> Option<&str> {
    let after = |text: &'_ str, head: &str| {
        let found = text.get(..head.len())?;
        found.eq_ignore_ascii_case(head).then_some(head.len())
    };
    let rest = &fragment[after(fragment, "zn-cite%3a")?..];
    let version = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let version = if version.len() < rest.len() {
        &version[after(version, "%3a")?..]
    } else {
        version
    };
    Some(&version[after(version, "v1%3a")?..])
}

/// Text with the emphasis a citation style can give it. Neighbours with equal emphasis are joined,
/// so two values are equal exactly when they look the same.
type Look = Vec<(String, InlineRunStyle)>;

fn push_look(look: &mut Look, text: &str, style: InlineRunStyle) {
    match look.last_mut() {
        _ if text.is_empty() => {}
        Some((last, last_style)) if *last_style == style => last.push_str(text),
        _ => look.push((text.to_owned(), style)),
    }
}

/// Bold or italic that the whole link has and the new text does not ask for comes from the text
/// around it (a heading, a block quote), so it stays.
fn context_of(old: &Look, new: &[StyledTextSegment]) -> InlineRunStyle {
    InlineRunStyle {
        bold: old.iter().all(|(_, s)| s.bold) && !new.iter().any(|s| s.style.bold),
        italic: old.iter().all(|(_, s)| s.italic) && !new.iter().any(|s| s.style.italic),
        ..Default::default()
    }
}

fn wanted_look(new: &[StyledTextSegment], context: InlineRunStyle) -> Look {
    let mut look = Look::new();
    for segment in new {
        let style = InlineRunStyle {
            bold: segment.style.bold || context.bold,
            italic: segment.style.italic || context.italic,
            ..segment.style
        };
        push_look(&mut look, &segment.text, style);
    }
    look
}

fn text_of(look: &Look) -> String {
    look.iter().map(|(text, _)| text.as_str()).collect()
}

// -----------------------------------------------------------------------------
// .docx
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum NoteKind {
    Footnote,
    Endnote,
}

#[derive(Debug, Clone)]
struct LinkRun {
    start: usize,
    end: usize,
    rpr: Option<String>,
    text: String,
}

#[derive(Debug, Clone)]
pub(super) struct DocxLink {
    pub(super) pos: usize,
    pub(super) target: LinkTarget,
    address: String,
    end: usize,
    runs: Vec<LinkRun>,
    /// Later parts of the same citation, which a word processor split into links of their own.
    split: Vec<(usize, usize)>,
    editable: bool,
}

/// A reference to a footnote or endnote in the document's text.
#[derive(Debug, Clone)]
pub(super) struct NoteReference {
    pub(super) pos: usize,
    pub(super) kind: NoteKind,
    pub(super) id: String,
}

struct OpenField {
    pos: usize,
    paragraph: usize,
    instruction: String,
    locked: bool,
    result_start: Option<usize>,
}

/// Address of a `HYPERLINK` field: `HYPERLINK "address" \l "place"`. `None` for other fields.
fn hyperlink_field_address(instruction: &str) -> Option<String> {
    let mut words = Vec::new();
    let mut rest = instruction.trim_start();
    while !rest.is_empty() {
        let (word, after) = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
            None => rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len())),
        };
        words.push(word);
        rest = after.trim_start();
    }
    let mut words = words.into_iter();
    if !words.next()?.eq_ignore_ascii_case("HYPERLINK") {
        return None;
    }
    let (mut address, mut place) = ("", "");
    while let Some(word) = words.next() {
        match word {
            "\\l" => place = words.next().unwrap_or_default(),
            "\\o" | "\\t" => {
                words.next();
            }
            _ if word.starts_with('\\') => {}
            _ => address = word,
        }
    }
    Some(join_address(address, place))
}

fn join_address(address: &str, place: &str) -> String {
    if place.is_empty() || LinkTarget::read(place).is_none() {
        address.to_owned()
    } else {
        place.to_owned()
    }
}

/// Addresses in a `.rels` part by relationship id.
pub(super) fn relationship_targets(rels_xml: &str) -> HashMap<String, String> {
    let mut targets = HashMap::new();
    let mut from = 0;
    while let Some(at) = rels_xml[from..].find("<Relationship ").map(|rel| from + rel) {
        let Some(tag) = parse_xml_tag_at(rels_xml, at) else {
            break;
        };
        let slice = &rels_xml[tag.start..tag.end];
        if let (Some(id), Some(target)) =
            (extract_xml_attr(slice, "Id"), extract_xml_attr(slice, "Target"))
        {
            targets.insert(id, target);
        }
        from = tag.end;
    }
    targets
}

fn attr_is_on(tag_slice: &str, name: &str) -> bool {
    extract_xml_attr(tag_slice, name).is_some_and(|v| !matches!(v.as_str(), "0" | "false" | "off"))
}

/// The citation links and note references in `range` of a part of a `.docx`, in order.
pub(super) fn docx_links(
    xml: &str,
    range: (usize, usize),
    targets: &HashMap<String, String>,
) -> (Vec<DocxLink>, Vec<NoteReference>) {
    let mut links: Vec<DocxLink> = Vec::new();
    let mut notes = Vec::new();
    let mut fields: Vec<OpenField> = Vec::new();
    let mut run_start = 0;
    let mut paragraph = 0;
    let bytes = xml.as_bytes();
    let mut i = range.0;
    while i < range.1 {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, i) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, i) else {
            i += 1;
            continue;
        };
        if tag.is_close {
            i = tag.end;
            continue;
        }
        let slice = &xml[tag.start..tag.end];
        let element_end = || find_matching_xml_element_end(xml, i, tag.name).unwrap_or(tag.end);
        let mut next = tag.end;
        match tag.name {
            "w:del" | "w:moveFrom" | "w:drawing" | "w:pict" | "w:object" | "mc:Fallback" => {
                next = element_end();
            }
            "w:sdt" if !tag.is_self_closing => {
                let end = element_end();
                let owned = sdt_tag_value(xml, i, end)
                    .is_some_and(|v| v == ZN_BIBLIOGRAPHY_TAG || v.starts_with(ZN_CITE_TAG_PREFIX));
                if owned {
                    next = end;
                }
            }
            "w:p" => paragraph = i,
            "w:r" => run_start = i,
            "w:footnoteReference" | "w:endnoteReference" => {
                if let Some(id) = extract_xml_attr(slice, "w:id") {
                    let kind = if tag.name == "w:footnoteReference" {
                        NoteKind::Footnote
                    } else {
                        NoteKind::Endnote
                    };
                    notes.push(NoteReference { pos: i, kind, id });
                }
            }
            "w:instrText" if !tag.is_self_closing => {
                next = element_end();
                if let Some(field) = fields.last_mut()
                    && field.result_start.is_none()
                    && let Some(len) = xml[tag.end..next].rfind("</")
                {
                    let text = &xml[tag.end..tag.end + len];
                    field.instruction.push_str(&decode_html_entities(text));
                }
            }
            "w:fldChar" => match extract_xml_attr(slice, "w:fldCharType").as_deref() {
                Some("begin") => fields.push(OpenField {
                    pos: run_start,
                    paragraph,
                    instruction: String::new(),
                    locked: attr_is_on(slice, "w:fldLock"),
                    result_start: None,
                }),
                Some("separate") => {
                    // text in the same run as the mark cannot be replaced on its own
                    if let Some(field) = fields.last_mut() {
                        field.result_start = xml[i..range.1]
                            .find("</w:r>")
                            .map(|rel| i + rel + "</w:r>".len())
                            .filter(|&end| !xml[i..end].contains("<w:t"));
                    }
                }
                Some("end") => {
                    let Some(field) = fields.pop() else {
                        i = next;
                        continue;
                    };
                    let run_end = xml[i..range.1]
                        .find("</w:r>")
                        .map_or(tag.end, |rel| i + rel + "</w:r>".len());
                    if field.paragraph == paragraph
                        && let Some(inner_start) = field.result_start
                        && inner_start <= run_start
                        && !xml[run_start..i].contains("<w:t")
                        && !inside_other_field(&fields)
                        && let Some(address) = hyperlink_field_address(&field.instruction)
                    {
                        push_docx_link(
                            xml,
                            address,
                            (field.pos, run_end),
                            (inner_start, run_start),
                            field.locked,
                            &mut links,
                        );
                    }
                }
                _ => {}
            },
            "w:hyperlink" | "w:fldSimple" if !tag.is_self_closing => {
                let end = element_end();
                let address = if tag.name == "w:hyperlink" {
                    let place = extract_xml_attr(slice, "w:anchor").unwrap_or_default();
                    let address = extract_xml_attr(slice, "r:id")
                        .and_then(|id| targets.get(&id))
                        .map_or("", String::as_str);
                    Some(join_address(address, &place))
                } else {
                    extract_xml_attr(slice, "w:instr").and_then(|v| hyperlink_field_address(&v))
                };
                let inner_end = xml[i..end].rfind("</").map_or(end, |rel| i + rel);
                match address {
                    None => next = end,
                    Some(address) if LinkTarget::read(&address).is_some() => {
                        next = end;
                        if !inside_other_field(&fields) {
                            let locked = attr_is_on(slice, "w:fldLock");
                            let inner = (tag.end, inner_end);
                            push_docx_link(xml, address, (i, end), inner, locked, &mut links);
                        }
                    }
                    Some(_) => {}
                }
            }
            _ => {}
        }
        i = next;
    }
    for link in &mut links {
        if link.goes_on_after_its_end(xml) {
            link.target = LinkTarget::Cut(link.address.clone());
        }
    }
    (links, notes)
}

/// Text inside a field that is not a link (Zotero's citations and reference list, a table of
/// contents) belongs to whoever writes that field.
fn inside_other_field(open: &[OpenField]) -> bool {
    open.iter()
        .any(|f| hyperlink_field_address(&f.instruction).is_none())
}

fn push_docx_link(
    xml: &str,
    address: String,
    (pos, end): (usize, usize),
    inner: (usize, usize),
    locked: bool,
    links: &mut Vec<DocxLink>,
) {
    let Some(target) = LinkTarget::read(&address) else {
        return;
    };
    let mut runs = Vec::new();
    let mut editable = !locked;
    let other_text = !collect_link_runs(xml, inner, &mut runs, &mut editable);
    if !other_text && runs.iter().all(|r| r.text.is_empty()) {
        return; // all of it is deleted, or it never had text
    }
    if let Some(previous) = links.last_mut()
        && previous.end == pos
        && previous.address == address
    {
        previous.split.push((pos, end));
        previous.end = end;
        previous.runs.append(&mut runs);
        previous.editable &= editable;
        return;
    }
    links.push(DocxLink {
        pos,
        target,
        address,
        end,
        runs,
        split: Vec::new(),
        editable,
    });
}

/// Reads the text runs of a link. Returns false when something else that is visible is in it.
fn collect_link_runs(
    xml: &str,
    (start, end): (usize, usize),
    runs: &mut Vec<LinkRun>,
    editable: &mut bool,
) -> bool {
    let mut only_text = true;
    let mut i = start;
    while let Some(at) = xml[i..end].find('<').map(|rel| i + rel) {
        if let Some(after) = skip_xml_special(xml, at) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, at) else {
            *editable = false;
            return only_text;
        };
        if tag.is_close {
            // the range starts and ends in different elements
            *editable = false;
            i = tag.end;
            continue;
        }
        let element_end = find_matching_xml_element_end(xml, at, tag.name).unwrap_or(tag.end);
        match tag.name {
            "w:r" => match read_link_run(xml, at, element_end) {
                Some(run) => runs.push(run),
                None => {
                    *editable = false;
                    only_text = false;
                }
            },
            "w:ins" | "w:moveTo" => {
                let inner_end = xml[at..element_end].rfind("</").map_or(element_end, |r| at + r);
                if !tag.is_self_closing {
                    only_text &= collect_link_runs(xml, (tag.end, inner_end), runs, editable);
                }
            }
            "w:del" | "w:moveFrom" => *editable = false,
            "w:proofErr" | "w:bookmarkStart" | "w:bookmarkEnd" | "w:commentRangeStart"
            | "w:commentRangeEnd" | "w:permStart" | "w:permEnd" => {}
            _ => *editable = false,
        }
        i = element_end;
    }
    only_text
}

fn read_link_run(xml: &str, start: usize, end: usize) -> Option<LinkRun> {
    let open = parse_xml_tag_at(xml, start)?;
    let mut run = LinkRun {
        start,
        end,
        rpr: None,
        text: String::new(),
    };
    if open.is_self_closing {
        return Some(run);
    }
    let mut i = open.end;
    while let Some(at) = xml[i..end].find('<').map(|rel| i + rel) {
        let tag = parse_xml_tag_at(xml, at)?;
        if tag.is_close {
            break;
        }
        let child_end = find_matching_xml_element_end(xml, at, tag.name)?;
        match tag.name {
            "w:rPr" => run.rpr = Some(xml[at..child_end].to_owned()),
            "w:t" if tag.is_self_closing => {}
            "w:t" => {
                let text = &xml[tag.end..child_end - "</w:t>".len()];
                run.text.push_str(&decode_html_entities(text));
            }
            "w:noBreakHyphen" => run.text.push('\u{2011}'),
            "w:lastRenderedPageBreak" => {}
            _ => return None,
        }
        i = child_end;
    }
    Some(run)
}

fn rpr_value(inner: &str, name: &str) -> Option<String> {
    let (start, _) = find_direct_child_element(inner, 0, inner.len(), name)?;
    let tag = parse_xml_tag_at(inner, start)?;
    Some(extract_xml_attr(&inner[tag.start..tag.end], "w:val").unwrap_or_default())
}

fn rpr_look(rpr: Option<&str>) -> InlineRunStyle {
    let inner = rpr_inner_xml(rpr);
    let on = |name| {
        rpr_value(inner, name)
            .is_some_and(|v| !matches!(v.as_str(), "0" | "false" | "off" | "none"))
    };
    let raised = rpr_value(inner, "w:vertAlign");
    InlineRunStyle {
        italic: on("w:i"),
        bold: on("w:b"),
        // Whether the link itself is underlined is not the citation style's business.
        underline: false,
        small_caps: on("w:smallCaps"),
        superscript: raised.as_deref() == Some("superscript"),
        subscript: raised.as_deref() == Some("subscript"),
    }
}

/// Run properties without the emphasis a citation style decides, except what `keep` holds.
fn rpr_base(rpr: Option<&str>, keep: InlineRunStyle) -> String {
    let inner = rpr_inner_xml(rpr);
    let mut base = String::from("<w:rPr>");
    let mut i = 0;
    while let Some(at) = inner[i..].find('<').map(|rel| i + rel) {
        let Some(tag) = parse_xml_tag_at(inner, at) else {
            break;
        };
        let end = find_matching_xml_element_end(inner, at, tag.name).unwrap_or(tag.end);
        let dropped = match tag.name {
            "w:i" | "w:iCs" => !keep.italic,
            "w:b" | "w:bCs" => !keep.bold,
            "w:smallCaps" | "w:vertAlign" => true,
            _ => false,
        };
        if !dropped {
            base.push_str(&inner[at..end]);
        }
        i = end;
    }
    base.push_str("</w:rPr>");
    base
}

impl DocxLink {
    pub(super) fn covers(&self, pos: usize) -> bool {
        (self.pos..self.end).contains(&pos)
    }

    /// LibreOffice ends a link at its first change of formatting when it saves `.docx`. The rest of
    /// the citation follows as plain text in the link's character style, where a new text for the
    /// link would leave it standing.
    fn goes_on_after_its_end(&self, xml: &str) -> bool {
        let style = |run: &LinkRun| rpr_value(rpr_inner_xml(run.rpr.as_deref()), "w:rStyle");
        let rest = &xml[self.end..];
        if !(rest.starts_with("<w:r>") || rest.starts_with("<w:r ")) {
            return false;
        }
        let next = find_matching_xml_element_end(xml, self.end, "w:r")
            .and_then(|end| read_link_run(xml, self.end, end));
        next.is_some_and(|next| {
            let next_style = style(&next);
            !next.text.is_empty()
                && next_style.is_some()
                && self.runs.last().and_then(style) == next_style
        })
    }

    pub(super) fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }

    /// The changes that make the link show `html`. Empty when it already does.
    pub(super) fn edits(&self, html: &str) -> Vec<Edit> {
        if !self.editable {
            return Vec::new();
        }
        let mut old = Look::new();
        for run in &self.runs {
            push_look(&mut old, &run.text, rpr_look(run.rpr.as_deref()));
        }
        let new = parse_citeproc_html_segments(html.trim());
        let context = context_of(&old, &new);
        let mut wanted = wanted_look(&new, context);
        for (_, style) in &mut wanted {
            style.underline = false;
        }
        let Some(first) = self.runs.iter().find(|r| !r.text.is_empty()) else {
            return Vec::new();
        };
        if old == wanted {
            return Vec::new();
        }
        let base = rpr_base(first.rpr.as_deref(), context);
        let mut edits = vec![(first.start, first.end, html_to_ooxml_runs(html, Some(&base)))];
        let split = |at: usize| self.split.iter().any(|&(s, e)| (s..e).contains(&at));
        for run in &self.runs {
            if run.start != first.start && !split(run.start) {
                edits.push((run.start, run.end, String::new()));
            }
        }
        edits.extend(self.split.iter().map(|&(s, e)| (s, e, String::new())));
        edits
    }
}

// -----------------------------------------------------------------------------
// .odt
// -----------------------------------------------------------------------------

/// A character style: the named style it builds on, and its own properties.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SpanStyle {
    parent: Option<String>,
    properties: BTreeMap<String, String>,
}

impl SpanStyle {
    fn look(&self) -> InlineRunStyle {
        let get = |name: &str| self.properties.get(name).map(String::as_str);
        let named = |name: &str| self.parent.as_deref() == Some(name);
        // "super 58%", "sub 58%", or how far up or down in percent
        let position = get("style:text-position").unwrap_or_default();
        let raised = position
            .split('%')
            .next()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(0.0);
        InlineRunStyle {
            italic: match get("fo:font-style") {
                Some(v) => v == "italic" || v == "oblique",
                None => named("Emphasis"),
            },
            bold: match get("fo:font-weight") {
                Some(v) => v == "bold" || v.parse::<u32>().is_ok_and(|w| w >= 600),
                None => named("Strong_20_Emphasis"),
            },
            underline: false,
            small_caps: get("fo:font-variant") == Some("small-caps"),
            superscript: position.starts_with("super") || raised > 0.0,
            subscript: position.starts_with("sub") || raised < 0.0,
        }
    }

    /// This style with its emphasis replaced by `look`.
    fn with_look(&self, look: InlineRunStyle) -> Self {
        let mut style = self.clone();
        style.properties.retain(|name, _| {
            !(name.contains("font-style")
                || name.contains("font-weight")
                || name == "style:text-position"
                || name == "fo:font-variant")
        });
        if matches!(style.parent.as_deref(), Some("Emphasis" | "Strong_20_Emphasis")) {
            style.parent = None;
        }
        let mut set = |name: &str, value: &str| {
            style.properties.insert(name.to_owned(), value.to_owned());
        };
        if look.italic {
            set("fo:font-style", "italic");
        }
        if look.bold {
            set("fo:font-weight", "bold");
        }
        if look.small_caps {
            set("fo:font-variant", "small-caps");
        }
        if look.superscript {
            set("style:text-position", "super 58%");
        } else if look.subscript {
            set("style:text-position", "sub 58%");
        }
        style
    }
}

/// The automatic character styles of a `content.xml`, and the ones links need on top.
#[derive(Debug, Default)]
pub(super) struct OdtStyles {
    by_name: BTreeMap<String, SpanStyle>,
    /// Definitions to add to `<office:automatic-styles>`.
    pub(super) added: String,
}

fn tag_attrs(tag_slice: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut rest = tag_slice;
    while let Some((before, after)) = rest.split_once('=') {
        let after = after.trim_start();
        let Some(quote) = after.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
            break;
        };
        let Some((value, next)) = after[1..].split_once(quote) else {
            break;
        };
        if let Some(name) = before.split_whitespace().next_back() {
            attrs.push((name.to_owned(), decode_html_entities(value)));
        }
        rest = next;
    }
    attrs
}

impl OdtStyles {
    pub(super) fn read(xml: &str) -> Self {
        let mut styles = Self::default();
        let Some(start) = xml.find("<office:automatic-styles>") else {
            return styles;
        };
        let end = xml.find("</office:automatic-styles>").unwrap_or(start);
        let mut i = start;
        while i < end
            && let Some(at) = xml[i..end].find("<style:style ").map(|rel| i + rel)
        {
            let Some(open) = parse_xml_tag_at(xml, at) else {
                break;
            };
            let style_end = find_matching_xml_element_end(xml, at, "style:style").unwrap_or(open.end);
            i = style_end;
            let mut style = SpanStyle::default();
            let mut name = String::new();
            let mut is_text = false;
            for (key, value) in tag_attrs(&xml[open.start..open.end]) {
                match key.as_str() {
                    "style:name" => name = value,
                    "style:family" => is_text = value == "text",
                    "style:parent-style-name" => style.parent = Some(value),
                    _ => {}
                }
            }
            if !is_text {
                continue;
            }
            if let Some(rel) = xml[open.end..style_end].find("<style:text-properties")
                && let Some(props) = parse_xml_tag_at(xml, open.end + rel)
            {
                style.properties = tag_attrs(&xml[props.start..props.end]).into_iter().collect();
            }
            styles.by_name.insert(name, style);
        }
        styles
    }

    fn resolve(&self, name: &str) -> SpanStyle {
        self.by_name.get(name).cloned().unwrap_or_else(|| SpanStyle {
            parent: Some(name.to_owned()),
            properties: BTreeMap::new(),
        })
    }

    /// Name of a style that looks like `style`, made when the document has none.
    fn name_for(&mut self, style: SpanStyle) -> Option<String> {
        if style.properties.is_empty() {
            return style.parent;
        }
        if let Some((name, _)) = self.by_name.iter().find(|(_, s)| **s == style) {
            return Some(name.clone());
        }
        let name = (1..)
            .map(|n| format!("ZnLink{n}"))
            .find(|name| !self.by_name.contains_key(name))?;
        let parent = style.parent.as_deref().map_or_else(String::new, |p| {
            format!(r#" style:parent-style-name="{}""#, escape_xml_attr(p))
        });
        let properties: String = style
            .properties
            .iter()
            .map(|(k, v)| format!(r#" {k}="{}""#, escape_xml_attr(v)))
            .collect();
        self.added.push_str(&format!(
            r#"<style:style style:name="{name}" style:family="text"{parent}><style:text-properties{properties}/></style:style>"#
        ));
        self.by_name.insert(name.clone(), style);
        Some(name)
    }
}

#[derive(Debug, Clone)]
pub(super) struct OdtLink {
    pub(super) pos: usize,
    pub(super) target: LinkTarget,
    /// Kind and number of the note the link is in.
    pub(super) note: Option<(NoteKind, u32)>,
    address: String,
    end: usize,
    inner: (usize, usize),
    pieces: Vec<(String, SpanStyle)>,
    split: Vec<(usize, usize)>,
    editable: bool,
}

/// The citation links in `range` of a `content.xml`, in order. `skip` is Zinc's reference list.
pub(super) fn odt_links(
    xml: &str,
    range: (usize, usize),
    skip: Option<(usize, usize)>,
    styles: &OdtStyles,
) -> Vec<OdtLink> {
    let mut links: Vec<OdtLink> = Vec::new();
    let (mut footnotes, mut endnotes) = (0, 0);
    let mut note = None;
    let mut i = range.0;
    while let Some(at) = xml[i..range.1].find('<').map(|rel| i + rel) {
        if let Some((_, skip_end)) = skip.filter(|s| (s.0..s.1).contains(&at)) {
            i = skip_end;
            continue;
        }
        if let Some(after) = skip_xml_special(xml, at) {
            i = after;
            continue;
        }
        let Some(tag) = parse_xml_tag_at(xml, at) else {
            i = at + 1;
            continue;
        };
        i = tag.end;
        if tag.is_close {
            if tag.name == "text:note" {
                note = None;
            }
            continue;
        }
        let slice = &xml[tag.start..tag.end];
        let element_end = || find_matching_xml_element_end(xml, at, tag.name).unwrap_or(tag.end);
        match tag.name {
            "text:tracked-changes" | "draw:frame" | "office:annotation" => i = element_end(),
            "text:section" => {
                if extract_xml_attr(slice, "text:name").is_some_and(|n| n.starts_with("ZOTERO_")) {
                    i = element_end();
                }
            }
            "text:bookmark-start" | "text:reference-mark-start" => {
                if let Some(name) = extract_xml_attr(slice, "text:name")
                    && (name.starts_with("ZOTERO_") || name.starts_with(ZN_CITE_TAG_PREFIX))
                {
                    let end = if tag.name == "text:bookmark-start" {
                        find_odt_bookmark_end(xml, tag.end, range.1, &name)
                    } else {
                        reference_mark_end(xml, tag.end, range.1, &name)
                    };
                    i = end.unwrap_or(tag.end);
                }
            }
            "text:note" => {
                note = if extract_xml_attr(slice, "text:note-class").as_deref() == Some("endnote") {
                    endnotes += 1;
                    Some((NoteKind::Endnote, endnotes))
                } else {
                    footnotes += 1;
                    Some((NoteKind::Footnote, footnotes))
                };
            }
            "text:a" if !tag.is_self_closing => {
                let end = element_end();
                let Some(address) = extract_xml_attr(slice, "xlink:href") else {
                    continue;
                };
                let Some(target) = LinkTarget::read(&address) else {
                    continue;
                };
                i = end;
                let inner = (tag.end, xml[at..end].rfind("</").map_or(end, |rel| at + rel));
                let mut pieces = Vec::new();
                let mut editable = true;
                let base = SpanStyle::default();
                collect_odt_pieces(xml, inner, &base, styles, &mut pieces, &mut editable);
                if pieces.is_empty() {
                    continue;
                }
                if let Some(previous) = links.last_mut()
                    && previous.end == at
                    && previous.address == address
                {
                    previous.split.push((at, end));
                    previous.end = end;
                    previous.pieces.append(&mut pieces);
                    previous.editable &= editable;
                    continue;
                }
                links.push(OdtLink {
                    pos: at,
                    target,
                    note,
                    address,
                    end,
                    inner,
                    pieces,
                    split: Vec::new(),
                    editable,
                });
            }
            _ => {}
        }
    }
    links
}

fn reference_mark_end(xml: &str, start: usize, end: usize, name: &str) -> Option<usize> {
    let mut i = start;
    while let Some(at) = xml[i..end].find("<text:reference-mark-end").map(|rel| i + rel) {
        let tag = parse_xml_tag_at(xml, at)?;
        if extract_xml_attr(&xml[tag.start..tag.end], "text:name").as_deref() == Some(name) {
            return Some(tag.end);
        }
        i = tag.end;
    }
    None
}

fn collect_odt_pieces(
    xml: &str,
    (start, end): (usize, usize),
    style: &SpanStyle,
    styles: &OdtStyles,
    pieces: &mut Vec<(String, SpanStyle)>,
    editable: &mut bool,
) {
    let mut i = start;
    while i < end {
        let at = xml[i..end].find('<').map_or(end, |rel| i + rel);
        if at > i {
            pieces.push((decode_html_entities(&xml[i..at]), style.clone()));
        }
        if at == end {
            break;
        }
        let Some(tag) = parse_xml_tag_at(xml, at) else {
            *editable = false;
            break;
        };
        let element_end = find_matching_xml_element_end(xml, at, tag.name).unwrap_or(tag.end);
        let slice = &xml[tag.start..tag.end];
        match tag.name {
            "text:span" if !tag.is_self_closing => {
                let mut own = extract_xml_attr(slice, "text:style-name")
                    .map(|name| styles.resolve(&name))
                    .unwrap_or_default();
                own.parent = own.parent.or_else(|| style.parent.clone());
                for (name, value) in &style.properties {
                    own.properties
                        .entry(name.clone())
                        .or_insert_with(|| value.clone());
                }
                let inner_end = xml[at..element_end].rfind("</").map_or(element_end, |r| at + r);
                collect_odt_pieces(xml, (tag.end, inner_end), &own, styles, pieces, editable);
            }
            "text:s" => {
                let count = extract_xml_attr(slice, "text:c")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1);
                pieces.push((" ".repeat(count.min(1_000)), style.clone()));
            }
            "text:span" | "text:soft-page-break" => {}
            _ => *editable = false,
        }
        i = element_end;
    }
}

impl OdtLink {
    pub(super) fn text(&self) -> String {
        self.pieces.iter().map(|(text, _)| text.as_str()).collect()
    }

    /// The changes that make the link show `html`. Empty when it already does.
    pub(super) fn edits(&self, html: &str, styles: &mut OdtStyles, styled: bool) -> Vec<Edit> {
        if !self.editable {
            return Vec::new();
        }
        let mut old = Look::new();
        for (text, style) in &self.pieces {
            push_look(&mut old, text, style.look());
        }
        let new = parse_citeproc_html_segments(html.trim());
        let context = context_of(&old, &new);
        let mut wanted = wanted_look(&new, context);
        for (_, style) in &mut wanted {
            style.underline = false;
        }
        if old == wanted || (!styled && text_of(&old) == text_of(&wanted)) {
            return Vec::new();
        }
        let base = &self.pieces[0].1;
        let mut inline = String::new();
        for (text, look) in &wanted {
            let look = if styled { *look } else { InlineRunStyle::default() };
            let text = escape_xml_text(text);
            match styles.name_for(base.with_look(look)) {
                Some(name) => {
                    let name = escape_xml_attr(&name);
                    inline.push_str(&format!(
                        r#"<text:span text:style-name="{name}">{text}</text:span>"#
                    ));
                }
                None => inline.push_str(&text),
            }
        }
        let mut edits = vec![(self.inner.0, self.inner.1, inline)];
        edits.extend(self.split.iter().map(|&(s, e)| (s, e, String::new())));
        edits
    }
}
