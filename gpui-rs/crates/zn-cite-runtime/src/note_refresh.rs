//! Keeps the citations and the reference list of a Markdown note current, inside the note itself.
//!
//! Zinc owns two things in a note, and nothing else in it ever changes:
//! - the visible text of a citation link, `[(Smith, 2024)](<any url>#zn-cite:v1:...)`, which is what
//!   pasting a rich citation into Obsidian gives;
//! - the reference list. `{{BIBLIOGRAPHY}}` or `<!-- ZINC_BIBLIOGRAPHY -->` says where it goes. Once
//!   filled it sits between `<!-- ZINC_BIBLIOGRAPHY -->` and `<!-- /ZINC_BIBLIOGRAPHY 1a2b3c4d -->`,
//!   which reading views do not show. The number is a checksum of the list, so a list somebody
//!   edited by hand is reported and left alone instead of being overwritten.
//!
//! Pandoc citations (`[@key]`) are read, for the list and the numbering, and stay as typed.

use std::collections::HashSet;
use std::fmt;
use std::ops::Range;

use anyhow::Result;
use serde_json::Value;

use crate::doc_scanner::{
    LibraryIndex, ScannedCitationItem, find_closing_delim, line_number_at, markdown_from_html,
    parse_pandoc_cluster_inner,
};
use crate::universal_cite::{UniversalCiteItem, decode_zn_cite_href};
use crate::{
    CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey,
};

const LINK_MARK: &str = "#zn-cite:v1:";
const LIST_PLACEHOLDER: &str = "{{BIBLIOGRAPHY}}";
const LIST_START: &str = "ZINC_BIBLIOGRAPHY";
const LIST_END: &str = "/ZINC_BIBLIOGRAPHY";

/// Longest link text or citation marker looked at, so stray brackets stay cheap.
const MAX_BRACKET_BYTES: usize = 8 * 1024;

/// The library a batch of notes is refreshed against, indexed once.
pub struct NoteLibrary<'a> {
    index: LibraryIndex<'a>,
    empty: bool,
}

impl<'a> NoteLibrary<'a> {
    pub fn new(items: &'a [Value]) -> Self {
        Self {
            index: LibraryIndex::build(items),
            empty: items.is_empty(),
        }
    }
}

/// Something in a note Zinc left as it is, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteProblem {
    UnknownKey { line: usize, key: String },
    UnknownStyle(String),
    EditedList { line: usize },
}

impl fmt::Display for NoteProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey { line, key } => {
                write!(f, "line {line}: \"{key}\" is not in your library")
            }
            Self::UnknownStyle(style) => {
                write!(f, "the citation style \"{style}\" is not installed")
            }
            Self::EditedList { line } => write!(
                f,
                "line {line}: the reference list was edited by hand, so Zinc leaves it alone"
            ),
        }
    }
}

/// What [`CiteRuntime::refresh_note`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoteRefresh {
    /// The new text of the note; `None` when it is up to date.
    pub text: Option<String>,
    /// The note has a citation link or a reference list, so Zinc keeps it current.
    pub maintained: bool,
    /// Citations found, Pandoc ones included.
    pub citations: usize,
    pub problems: Vec<NoteProblem>,
}

/// Whether `text` can hold anything [`CiteRuntime::refresh_note`] would change. Cheap enough to ask
/// of every note in a vault.
pub fn note_may_be_maintained(text: &str) -> bool {
    text.contains(LINK_MARK) || text.contains(LIST_PLACEHOLDER) || text.contains(LIST_START)
}

struct NoteItem {
    /// Library keys that name the item, best first.
    keys: Vec<String>,
    /// The citation as the formatter takes it; `id` is filled in once the item is found.
    cite: CiteClusterItem,
}

pub(crate) struct NoteCitation {
    pub(crate) span: Range<usize>,
    /// The visible text of a citation link; `None` for a Pandoc citation.
    pub(crate) link_text: Option<Range<usize>>,
    items: Vec<NoteItem>,
}

struct ListSlot {
    span: Range<usize>,
    /// What stands between the two markers and the checksum in the second one, once filled.
    filled: Option<(Range<usize>, Option<u32>)>,
}

#[derive(Default)]
struct NoteScan {
    citations: Vec<NoteCitation>,
    lists: Vec<ListSlot>,
    style: Option<String>,
}

impl CiteRuntime {
    /// Bring the citation links and reference lists of `note` up to date with `library`, in
    /// `default_style` or the style the note's own properties name (`zinc-style` or `csl`).
    pub fn refresh_note(
        &self,
        note: &str,
        library: &NoteLibrary<'_>,
        default_style: &str,
    ) -> Result<NoteRefresh> {
        if !note_may_be_maintained(note) {
            return Ok(NoteRefresh::default());
        }
        let scan = scan_note(note);
        let has_links = scan.citations.iter().any(|c| c.link_text.is_some());
        let mut out = NoteRefresh {
            maintained: has_links || !scan.lists.is_empty(),
            citations: scan.citations.len(),
            ..NoteRefresh::default()
        };
        // An empty library is one that is still loading or was opened by mistake.
        if !out.maintained || library.empty {
            return Ok(out);
        }
        let style = scan.style.as_deref().unwrap_or(default_style);
        let Ok(summary) = self.style_summary(style, None) else {
            out.problems
                .push(NoteProblem::UnknownStyle(style.to_owned()));
            return Ok(out);
        };

        let mut clusters: Vec<CiteCluster> = Vec::with_capacity(scan.citations.len());
        // For each cluster, the link text it replaces.
        let mut links: Vec<Option<Range<usize>>> = Vec::with_capacity(scan.citations.len());
        let mut cited: HashSet<String> = HashSet::new();
        let mut cited_values: Vec<Value> = Vec::new();
        for citation in scan.citations {
            let mut items = Vec::with_capacity(citation.items.len());
            let mut complete = true;
            for NoteItem { keys, mut cite } in citation.items {
                let found = keys.iter().find_map(|key| library.index.resolve_key(key));
                let Some(found) = found else {
                    complete = false;
                    out.problems.push(NoteProblem::UnknownKey {
                        line: line_number_at(note, citation.span.start),
                        key: keys.last().cloned().unwrap_or_default(),
                    });
                    continue;
                };
                if cited.insert(found.item_key.clone()) {
                    cited_values.push(found.value.clone());
                }
                cite.id.clone_from(&found.item_key);
                items.push(cite);
            }
            if items.is_empty() {
                continue;
            }
            clusters.push(CiteCluster {
                id: format!("note-{}", clusters.len() + 1),
                items,
                note_index: (summary.class == "note").then(|| clusters.len() as u32 + 1),
                unsorted: false,
            });
            // Leaving out a source that is not in the library would lose it from the text.
            links.push(citation.link_text.filter(|_| complete));
        }
        // Nothing resolves: this is another library, not a note that lost all its sources.
        if clusters.is_empty() && !out.problems.is_empty() {
            return Ok(out);
        }

        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        let mut entries: Vec<String> = Vec::new();
        if !clusters.is_empty() {
            let formatted = self.format_document_once(
                &CiteSessionKey::new("note-refresh", style, None, CiteOutputFormat::Html),
                CiteRuntimeEngine::CiteprocRs,
                &cited_values,
                &clusters,
                &[],
                !scan.lists.is_empty(),
            )?;
            for (link, html) in links.iter().zip(formatted.citations.unwrap_or_default()) {
                let Some(range) = link else { continue };
                let text = note_markdown(&html);
                if !text.is_empty() && !same_words(&note[range.clone()], &text) {
                    edits.push((range.clone(), text));
                }
            }
            entries = formatted
                .bibliography_detail
                .map(|detail| detail.entries)
                .unwrap_or_default()
                .iter()
                .map(|entry| note_markdown(&entry.html))
                .filter(|entry| !entry.is_empty())
                .collect();
        }
        let eol = match note.find('\n') {
            Some(at) if note[..at].ends_with('\r') => "\r\n",
            _ => "\n",
        };
        for slot in &scan.lists {
            match list_edit(note, slot, &entries, eol) {
                ListEdit::UpToDate => {}
                ListEdit::Edited => out.problems.push(NoteProblem::EditedList {
                    line: line_number_at(note, slot.span.start),
                }),
                ListEdit::Write(text) => edits.push((slot.span.clone(), text)),
            }
        }
        if edits.is_empty() {
            return Ok(out);
        }
        edits.sort_unstable_by_key(|(range, _)| range.start);
        let mut text = String::with_capacity(note.len() + 1024);
        let mut at = 0;
        for (range, new) in &edits {
            text.push_str(&note[at..range.start]);
            text.push_str(new);
            at = range.end;
        }
        text.push_str(&note[at..]);
        out.text = Some(text);
        Ok(out)
    }
}

enum ListEdit {
    UpToDate,
    Edited,
    Write(String),
}

fn list_edit(note: &str, slot: &ListSlot, entries: &[String], eol: &str) -> ListEdit {
    let sum = checksum(entries.iter().map(String::as_str));
    match &slot.filled {
        Some((body, written)) => {
            let body = &note[body.clone()];
            let now = checksum([body]);
            if *written != Some(now) && !body.trim().is_empty() {
                return ListEdit::Edited;
            }
            if now == sum && !entries.is_empty() {
                return ListEdit::UpToDate;
            }
        }
        // Templates carry an empty placeholder: it waits for the first citation.
        None if entries.is_empty() => return ListEdit::UpToDate,
        None => {}
    }
    if entries.is_empty() {
        return ListEdit::Write(format!("<!-- {LIST_START} -->"));
    }

    // In a quote or callout every line of the list repeats the marks in front of the placeholder.
    let line_start = note[..slot.span.start].rfind('\n').map_or(0, |at| at + 1);
    let lead = &note[line_start..slot.span.start];
    let lead = if lead.bytes().all(|b| matches!(b, b'>' | b' ' | b'\t')) {
        lead
    } else {
        ""
    };
    let blank = lead.trim_end();
    let mut text = format!("<!-- {LIST_START} -->");
    for entry in entries {
        for part in [eol, blank, eol, lead, entry] {
            text.push_str(part);
        }
    }
    for part in [eol, blank, eol, lead] {
        text.push_str(part);
    }
    text.push_str(&format!("<!-- {LIST_END} {sum:08x} -->"));
    let rest = note[slot.span.end..].lines().next().unwrap_or("");
    if !rest.trim().is_empty() {
        text.push_str(eol);
        text.push_str(eol);
    }
    ListEdit::Write(text)
}

/// FNV-1a over everything but white space and quote marks, which editors move around.
fn checksum<'t>(texts: impl IntoIterator<Item = &'t str>) -> u32 {
    let mut hash = 0x811c_9dc5_u32;
    for byte in texts.into_iter().flat_map(str::bytes) {
        if !byte.is_ascii_whitespace() && byte != b'>' {
            hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
        }
    }
    hash
}

fn same_words(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// Formatted citation HTML as one line of Markdown that shows exactly that text.
pub(crate) fn note_markdown(html: &str) -> String {
    let text = markdown_from_html(html, push_escaped);
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Append plain text, escaping what Markdown or Obsidian would read as syntax. Inside a web
/// address, where a backslash would end up in the link, the same characters are percent-encoded.
fn push_escaped(text: &str, out: &mut String) {
    let mut in_url = false;
    let mut before = out.chars().next_back();
    for (at, ch) in text.char_indices() {
        let rest = &text[at..];
        if ch.is_whitespace() {
            in_url = false;
        } else if rest.starts_with("https://") || rest.starts_with("http://") {
            in_url = true;
        }
        let next = rest[ch.len_utf8()..].chars().next();
        if in_url {
            match ch {
                '[' | ']' | '<' | '>' | '*' | '`' | '|' | '\\' => {
                    out.push_str(&format!("%{:02X}", u32::from(ch)));
                }
                _ => out.push(ch),
            }
        } else {
            let special = match ch {
                '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '$' | '|' | '~' => true,
                '=' | '%' => next == Some(ch) || before == Some(ch),
                '#' => {
                    before.is_none_or(char::is_whitespace) && next.is_some_and(char::is_alphanumeric)
                }
                _ => false,
            };
            if special {
                out.push('\\');
            }
            out.push(ch);
        }
        before = Some(ch);
    }
}

/// The citation links of `doc`, for the scanner that exports a formatted copy.
pub(crate) fn citation_links(doc: &str) -> Vec<(NoteCitation, Vec<ScannedCitationItem>)> {
    if !doc.contains(LINK_MARK) {
        return Vec::new();
    }
    scan_note(doc)
        .citations
        .into_iter()
        .filter(|citation| citation.link_text.is_some())
        .map(|citation| {
            let items = citation
                .items
                .iter()
                .map(|item| ScannedCitationItem {
                    citekey: item.keys.first().cloned(),
                    locator: item.cite.locator.clone(),
                    label: item.cite.label.clone(),
                    prefix: item.cite.prefix.clone(),
                    suffix: item.cite.suffix.clone(),
                    suppress_author: item.cite.suppress_author,
                    raw_segment: item.keys.last().cloned().unwrap_or_default(),
                    ..ScannedCitationItem::default()
                })
                .collect();
            (citation, items)
        })
        .collect()
}

// -----------------------------------------------------------------------------
// Reading a note
// -----------------------------------------------------------------------------

fn scan_note(doc: &str) -> NoteScan {
    let mut scan = NoteScan::default();
    let mut i = if doc.starts_with('\u{feff}') { 3 } else { 0 };
    if let Some((end, style)) = front_matter(doc, i) {
        i = end;
        scan.style = style;
    }
    let code = code_lines(doc, i);
    let mut code = code.iter().peekable();
    let bytes = doc.as_bytes();
    let mut paragraph_end = i;

    while i < bytes.len() {
        while let Some(range) = code.peek() {
            if i < range.start {
                break;
            }
            i = i.max(range.end);
            code.next();
        }
        if i >= bytes.len() {
            break;
        }
        if i >= paragraph_end {
            paragraph_end = end_of_paragraph(doc, i);
        }
        // Everything matched below is ASCII, so `i` is on a character boundary in those arms.
        i = match bytes[i] {
            b'\\' => i + 2,
            b'`' => after_code_span(bytes, i, paragraph_end),
            b'$' => after_math(doc, i, paragraph_end),
            b'%' if doc[i..].starts_with("%%") => {
                doc[i + 2..].find("%%").map_or(i + 2, |at| i + 2 + at + 2)
            }
            b'<' => read_html(doc, i, &mut scan),
            b'{' if doc[i..].starts_with(LIST_PLACEHOLDER) => {
                let end = i + LIST_PLACEHOLDER.len();
                scan.lists.push(ListSlot {
                    span: i..end,
                    filled: None,
                });
                end
            }
            b'[' => read_bracket(doc, i, paragraph_end, &mut scan),
            _ => i + 1,
        };
    }
    scan
}

/// The end of the YAML properties that open a note, and the citation style they name.
fn front_matter(doc: &str, start: usize) -> Option<(usize, Option<String>)> {
    let mut lines = doc[start..].split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let mut end = start + first.len();
    let mut style = None;
    let mut csl = None;
    for line in lines {
        end += line.len();
        let line = line.trim_end();
        if line == "---" || line == "..." {
            return Some((end, style.or(csl)));
        }
        if let Some(value) = line.strip_prefix("zinc-style:") {
            style = yaml_text(value).map(str::to_owned);
        } else if let Some(value) = line.strip_prefix("csl:") {
            // Pandoc names a file or an address; the style is its last part.
            csl = yaml_text(value)
                .and_then(|path| path.rsplit(['/', '\\']).next())
                .map(|name| name.strip_suffix(".csl").unwrap_or(name).to_owned())
                .filter(|name| !name.is_empty());
        }
    }
    None
}

fn yaml_text(value: &str) -> Option<&str> {
    let value = value.trim();
    let quoted = ['"', '\'']
        .iter()
        .find_map(|&quote| value.strip_prefix(quote)?.split(quote).next());
    let value = quoted.unwrap_or_else(|| value.split(" #").next().unwrap_or("").trim_end());
    (!value.is_empty() && !value.starts_with('#')).then_some(value)
}

/// The lines of fenced and indented code blocks from `start` on, also inside quotes and lists.
fn code_lines(doc: &str, start: usize) -> Vec<Range<usize>> {
    struct Fence {
        mark: u8,
        length: usize,
        quotes: usize,
    }
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut fence: Option<Fence> = None;
    let mut after_blank = true;
    // Column the text of the current list item starts at: code sits four further in.
    let mut text_column = 0;
    let mut at = start;
    for line in doc[start..].split_inclusive('\n') {
        let range = at..at + line.len();
        at = range.end;
        let (quotes, rest) = strip_quote_marks(line);
        let body = rest.trim_start_matches([' ', '\t']);
        let indent = rest[..rest.len() - body.len()]
            .bytes()
            .fold(0, |column, b| if b == b'\t' { column / 4 * 4 + 4 } else { column + 1 });
        let run = |mark: u8| body.bytes().take_while(|&b| b == mark).count();

        if let Some(open) = &fence {
            if quotes >= open.quotes {
                let length = run(open.mark);
                if length >= open.length && body[length..].trim().is_empty() {
                    fence = None;
                }
                out.push(range);
                after_blank = false;
                continue;
            }
            fence = None;
        }
        if body.trim().is_empty() {
            after_blank = true;
            continue;
        }
        let opening = [b'`', b'~']
            .into_iter()
            .map(|mark| (mark, run(mark)))
            .find(|&(_, length)| length >= 3);
        if let Some((mark, length)) = opening
            && !(mark == b'`' && body[length..].contains('`'))
        {
            fence = Some(Fence {
                mark,
                length,
                quotes,
            });
            out.push(range);
            after_blank = false;
            continue;
        }
        let was_code = out.last().is_some_and(|last| last.end == range.start);
        if indent >= text_column + 4 && (after_blank || was_code) {
            out.push(range);
            after_blank = false;
            continue;
        }
        let marker = list_marker_width(body);
        if marker > 0 {
            text_column = indent + marker;
        } else if indent == 0 && after_blank {
            text_column = 0;
        }
        after_blank = false;
    }
    out
}

/// How many `>` marks open `line`, and what follows them.
fn strip_quote_marks(line: &str) -> (usize, &str) {
    let mut rest = line;
    let mut quotes = 0;
    loop {
        let body = rest.trim_start_matches(' ');
        let Some(inner) = body.strip_prefix('>').filter(|_| rest.len() - body.len() < 4) else {
            return (quotes, rest);
        };
        quotes += 1;
        rest = inner.strip_prefix(' ').unwrap_or(inner);
    }
}

/// The width of the list marker `body` starts with, its space included; 0 when it has none.
fn list_marker_width(body: &str) -> usize {
    let bytes = body.as_bytes();
    let mark = match bytes[0] {
        b'-' | b'+' | b'*' => 1,
        _ => {
            let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits == 0 || digits > 9 || !matches!(bytes.get(digits), Some(b'.' | b')')) {
                return 0;
            }
            digits + 1
        }
    };
    match bytes.get(mark) {
        None | Some(b' ' | b'\t' | b'\r' | b'\n') => mark + 1,
        Some(_) => 0,
    }
}

/// The start of the next blank line after `from`, or the end of `doc`.
fn end_of_paragraph(doc: &str, from: usize) -> usize {
    let mut at = from;
    for line in doc[from..].split_inclusive('\n') {
        if at > from && strip_quote_marks(line).1.trim().is_empty() {
            return at;
        }
        at += line.len();
    }
    at
}

fn after_code_span(bytes: &[u8], start: usize, end: usize) -> usize {
    let run = |at: usize| bytes[at..].iter().take_while(|&&b| b == b'`').count();
    let ticks = run(start);
    let mut at = start + ticks;
    while at < end {
        let here = run(at);
        if here == ticks {
            return at + ticks;
        }
        at += here.max(1);
    }
    start + ticks
}

fn after_math(doc: &str, start: usize, paragraph_end: usize) -> usize {
    if doc[start..].starts_with("$$") {
        return doc[start + 2..]
            .find("$$")
            .map_or(start + 2, |at| start + 2 + at + 2);
    }
    let bytes = doc.as_bytes();
    if bytes.get(start + 1).is_none_or(u8::is_ascii_whitespace) {
        return start + 1;
    }
    let mut at = start + 1;
    while at < paragraph_end {
        match bytes[at] {
            b'\\' => at += 1,
            b'$' if !bytes[at - 1].is_ascii_whitespace()
                && !bytes.get(at + 1).is_some_and(u8::is_ascii_digit) =>
            {
                return at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    start + 1
}

/// Read the comment or tag at `start`; returns where to go on.
fn read_html(doc: &str, start: usize, scan: &mut NoteScan) -> usize {
    if doc[start..].starts_with("<!--") {
        let Some((text, end)) = comment_at(doc, start) else {
            return doc.len();
        };
        if text != LIST_START {
            return end;
        }
        // The list is filled when its end marker comes before any other start marker.
        let mut at = end;
        while let Some(next) = doc[at..].find("<!--").map(|rel| at + rel) {
            let Some((text, next_end)) = comment_at(doc, next) else {
                break;
            };
            if let Some(sum) = text.strip_prefix(LIST_END) {
                scan.lists.push(ListSlot {
                    span: start..next_end,
                    filled: Some((end..next, u32::from_str_radix(sum.trim(), 16).ok())),
                });
                return next_end;
            }
            if text == LIST_START {
                break;
            }
            at = next_end;
        }
        scan.lists.push(ListSlot {
            span: start..end,
            filled: None,
        });
        return end;
    }
    for name in ["pre", "code", "script", "style"] {
        let tag = &doc.as_bytes()[start + 1..];
        if tag.len() > name.len()
            && tag[..name.len()].eq_ignore_ascii_case(name.as_bytes())
            && matches!(tag[name.len()], b'>' | b' ' | b'\t' | b'\r' | b'\n')
        {
            let close = format!("</{name}");
            let found = tag
                .windows(close.len())
                .position(|part| part.eq_ignore_ascii_case(close.as_bytes()));
            return found.map_or(start + 1, |at| start + 1 + at + close.len());
        }
    }
    start + 1
}

/// The trimmed text of the comment that opens at `start`, and where it ends.
fn comment_at(doc: &str, start: usize) -> Option<(&str, usize)> {
    let open = start + 4;
    let close = open + doc[open..].find("-->")?;
    Some((doc[open..close].trim(), close + 3))
}

/// Read the `[` at `start`: a link, a wikilink or a Pandoc citation. Returns where to go on.
fn read_bracket(doc: &str, start: usize, paragraph_end: usize, scan: &mut NoteScan) -> usize {
    let bytes = doc.as_bytes();
    let mut limit = paragraph_end.min(start + 1 + MAX_BRACKET_BYTES);
    while !doc.is_char_boundary(limit) {
        limit -= 1;
    }
    let close =
        find_closing_delim(&doc[start + 1..limit], b'[', b']').map(|at| start + 1 + at);

    if let Some(close) = close
        && bytes.get(close + 1) == Some(&b'(')
        && let Some((address, end)) = link_address(&doc[..paragraph_end], close + 2)
    {
        let image = start > 0 && bytes[start - 1] == b'!';
        if !image
            && address.contains(LINK_MARK)
            && let Some(items) = decode_zn_cite_href(&address)
        {
            scan.citations.push(NoteCitation {
                span: start..end,
                link_text: Some(start + 1..close),
                items: items.iter().map(link_item).collect(),
            });
        }
        return end;
    }
    if doc[start..].starts_with("[[") {
        return doc[start..paragraph_end]
            .find("]]")
            .map_or(start + 2, |at| start + at + 2);
    }
    let Some(close) = close else {
        return start + 1;
    };
    // `[label]: address` defines a link.
    let opens_line = doc[..start]
        .rsplit('\n')
        .next()
        .is_none_or(|before| before.trim().is_empty());
    if (opens_line && bytes.get(close + 1) == Some(&b':')) || !doc[start..close].contains('@') {
        return start + 1;
    }
    let Some(items) = parse_pandoc_cluster_inner(&doc[start + 1..close]) else {
        return start + 1;
    };
    scan.citations.push(NoteCitation {
        span: start..close + 1,
        link_text: None,
        items: items.into_iter().map(pandoc_item).collect(),
    });
    close + 1
}

/// The address of the link whose `(` ends at `start`, with escapes resolved, and the end of the link.
fn link_address(doc: &str, start: usize) -> Option<(String, usize)> {
    let bytes = doc.as_bytes();
    let mut at = start;
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    let angled = bytes.get(at) == Some(&b'<');
    if angled {
        at += 1;
    }
    let mut address = String::new();
    let mut depth = 0_usize;
    let mut from = at;
    loop {
        match *bytes.get(at)? {
            b'\\' if bytes.get(at + 1).is_some_and(u8::is_ascii_punctuation) => {
                address.push_str(&doc[from..at]);
                from = at + 1;
                at += 1;
            }
            b'>' if angled => break,
            b'(' if !angled => depth += 1,
            b')' if !angled && depth == 0 => break,
            b')' if !angled => depth -= 1,
            b if b.is_ascii_whitespace() && !angled => break,
            _ => {}
        }
        at += 1;
    }
    address.push_str(&doc[from..at]);
    // An optional title in quotes comes before the closing parenthesis.
    let mut quote = None;
    if angled {
        at += 1;
    }
    loop {
        let byte = *bytes.get(at)?;
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b')' => return Some((address, at + 1)),
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if !byte.is_ascii_whitespace() => return None,
            None => {}
        }
        at += 1;
    }
}

fn link_item(item: &UniversalCiteItem) -> NoteItem {
    let mut keys = vec![item.id.clone()];
    if item.effective_citekey() != item.id {
        keys.push(item.effective_citekey().to_owned());
    }
    NoteItem {
        keys,
        cite: item.to_cite_cluster_item(),
    }
}

fn pandoc_item(item: ScannedCitationItem) -> NoteItem {
    NoteItem {
        keys: item.citekey.into_iter().collect(),
        cite: CiteClusterItem {
            id: String::new(),
            locator: item.locator,
            label: item.label,
            prefix: item.prefix,
            suffix: item.suffix,
            suppress_author: item.suppress_author,
            author_only: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn library() -> Vec<Value> {
        let article = |key: &str, citekey: &str, last: &str, title: &str, year: &str| {
            json!({
                "key": key, "citationKey": citekey, "itemType": "journalArticle", "title": title,
                "creators": [{"creatorType": "author", "firstName": "Jane", "lastName": last}],
                "publicationTitle": "The Lancet", "volume": "395", "pages": "100-110", "date": year,
                "DOI": "10.1000/a_b_c"
            })
        };
        vec![
            article("SMITH20A", "smith2020", "Smith", "Hepatic *resection* outcomes", "2020"),
            article("JONES21A", "jones2021", "Jones", "Trial design", "2021"),
        ]
    }

    fn refresh_in(note: &str, style: &str) -> NoteRefresh {
        let items = library();
        CiteRuntime::new()
            .refresh_note(note, &NoteLibrary::new(&items), style)
            .expect("refresh note")
    }

    /// Refresh, and check that a second refresh finds nothing left to do.
    fn settled(note: &str, style: &str) -> String {
        let text = refresh_in(note, style).text.expect("the note changes");
        assert_eq!(refresh_in(&text, style).text, None, "not stable:\n{text}");
        text
    }

    #[test]
    fn link_text_is_refreshed_and_everything_else_is_kept() {
        let note = "See [old](https://x.org/a_(b)#zn-cite:v1:smith2020|id=SMITH20A|loc=12 \"t\") \
                    and [other](https://x.org) and [@jones2021].\n";
        assert_eq!(
            settled(note, "apa"),
            "See [(Smith, 2020, p. 12)](https://x.org/a_(b)#zn-cite:v1:smith2020|id=SMITH20A|loc=12 \"t\") \
             and [other](https://x.org) and [@jones2021].\n"
        );
    }

    #[test]
    fn numeric_citations_follow_the_order_in_the_note_and_never_become_wikilinks() {
        let note = "[@jones2021] then [x](#zn-cite:v1:smith2020), [[1]](#zn-cite:v1:jones2021).\n";
        let text = settled(note, "ieee");
        assert_eq!(
            text,
            "[@jones2021] then [\\[2\\]](#zn-cite:v1:smith2020), [\\[1\\]](#zn-cite:v1:jones2021).\n"
        );
    }

    #[test]
    fn the_reference_list_fills_refreshes_and_empties() {
        let first = settled("A [@smith2020].\n\n## References\n\n{{BIBLIOGRAPHY}}\n\nEnd ^block\n", "apa");
        assert!(first.starts_with(
            "A [@smith2020].\n\n## References\n\n<!-- ZINC_BIBLIOGRAPHY -->\n\nSmith, J. (2020)."
        ), "{first}");
        assert!(first.contains("Hepatic \\*resection\\* outcomes"), "{first}");
        assert!(first.contains("https://doi.org/10.1000/a_b_c"), "{first}");
        assert!(first.ends_with(" -->\n\nEnd ^block\n"), "{first}");

        let second = settled(&first.replace("[@smith2020]", "[@smith2020; @jones2021]"), "apa");
        assert!(second.contains("Trial design") && second.contains("Smith, J."), "{second}");
        assert_eq!(second.matches("ZINC_BIBLIOGRAPHY").count(), 2);

        let none = refresh_in(&second.replace("[@smith2020; @jones2021]", "nothing"), "apa");
        assert_eq!(
            none.text.as_deref(),
            Some("A nothing.\n\n## References\n\n<!-- ZINC_BIBLIOGRAPHY -->\n\nEnd ^block\n")
        );
    }

    #[test]
    fn numbered_reference_lists_keep_a_space_after_the_number() {
        let text = settled("[@jones2021]\n\n{{BIBLIOGRAPHY}}\n", "vancouver");
        assert!(text.contains("\n1. Jones J. Trial design."), "{text}");
    }

    #[test]
    fn a_list_edited_by_hand_is_reported_and_kept() {
        let filled = settled("[@smith2020]\n\n{{BIBLIOGRAPHY}}\n", "apa");
        let typed = filled.replace("\n\n<!-- /", "\n\nMy own paragraph.\n\n<!-- /");
        let edited = typed.replace("[@smith2020]", "[@jones2021]");
        let result = refresh_in(&edited, "apa");
        assert_eq!(result.text, None);
        assert_eq!(result.problems, [NoteProblem::EditedList { line: 3 }]);
        // Blank lines an editor adds or removes are not an edit.
        let reflowed = filled.replace("\n\n<!-- /", "\n<!-- /");
        assert_eq!(refresh_in(&reflowed, "apa").text, None);
        assert!(refresh_in(&reflowed.replace("smith2020", "jones2021"), "apa").text.is_some());
    }

    #[test]
    fn a_list_in_a_callout_stays_in_the_callout() {
        let text = settled("[@smith2020; @jones2021]\n\n> [!quote]- References\n> {{BIBLIOGRAPHY}}\n\nEnd\n", "apa");
        let callout = text.split("\n\n").nth(1).unwrap();
        assert!(callout.lines().all(|line| line.starts_with('>')), "{text}");
        assert!(callout.contains("\n> <!-- ZINC_BIBLIOGRAPHY -->\n>\n> Jones"), "{text}");
        assert!(text.ends_with(" -->\n\nEnd\n"), "{text}");
    }

    #[test]
    fn code_math_wikilinks_embeds_comments_and_frontmatter_are_not_read() {
        let link = "[x](#zn-cite:v1:smith2020)";
        for untouched in [
            format!("---\ntitle: \"{link}\"\nnote: {{{{BIBLIOGRAPHY}}}}\n---\n"),
            format!("```md\n{link}\n{{{{BIBLIOGRAPHY}}}}\n```\n"),
            format!("> [!tip]\n> ~~~\n> {link}\n> ~~~\n"),
            format!("- item\n\n  ```\n  {link}\n  ```\n"),
            format!("text\n\n    {link}\n\n    {{{{BIBLIOGRAPHY}}}}\n"),
            format!("`{link}` and `` ` {link} ``\n"),
            format!("$a_{{{link}}}$ and\n\n$$\n{link}\n\n$$\n"),
            format!("[[Note {link}]] ![[Pic {link}]] ![alt](#zn-cite:v1:smith2020)\n"),
            format!("%%\n{link}\n\n%% <!-- {link} -->\n"),
            format!("<pre>\n{link}\n</pre> <code>{link}</code>\n"),
            format!("\\{link}\n"),
        ] {
            let note = format!("{untouched}\n[@jones2021]\n");
            let result = refresh_in(&note, "apa");
            assert_eq!(result.text, None, "changed: {note}");
            assert_eq!(result.citations, 1, "read: {note}");
        }
    }

    #[test]
    fn citations_in_lists_quotes_and_tables_are_read() {
        for (before, after) in [
            ("1. a\n\n   ", "\n"),
            ("- a\n    - ", "\n"),
            ("> [!note] Title\n> ", " ^id\n"),
            ("| a |\n|---|\n| ", " |\n"),
            ("Costs $5, ", " costs $6.\n"),
            ("An unclosed ` tick\n\n", "\n"),
        ] {
            let note = format!("{before}[x](#zn-cite:v1:smith2020){after}");
            assert_eq!(
                settled(&note, "apa"),
                format!("{before}[(Smith, 2020)](#zn-cite:v1:smith2020){after}")
            );
        }
        // Obsidian escapes the `|` of an address inside a table.
        let table = "| [x](#zn-cite:v1:smith2020\\|id=SMITH20A\\|loc=3) |\n";
        assert!(settled(table, "apa").contains("[(Smith, 2020, p. 3)](#zn-cite:v1:smith2020\\|id="));
    }

    #[test]
    fn an_address_with_encoded_separators_is_read_and_kept_as_it_is() {
        // What pasting Zinc's rich citation into Obsidian gives, in and outside a table.
        let address = "#zn-cite:v1:smith2020%7Cid=SMITH20A%7Cloc=12;jones2021%7Cid=JONES21A";
        for (before, after) in [("", "\n"), ("| a |\n|---|\n| ", " |\n")] {
            assert_eq!(
                settled(&format!("{before}[\\[7\\]]({address}){after}"), "ieee"),
                format!("{before}[\\[1, p. 12\\], \\[2\\]]({address}){after}")
            );
        }
        let current = format!("[\\[1, p. 12\\], \\[2\\]]({address})\n");
        assert_eq!(refresh_in(&current, "ieee").text, None);
    }

    #[test]
    fn unknown_keys_are_reported_and_their_text_is_kept() {
        let note = "[Old text](#zn-cite:v1:smith2020;gone1999)\n[@smith2020; @typo]\n\n{{BIBLIOGRAPHY}}\n";
        let result = refresh_in(note, "apa");
        assert_eq!(
            result.problems,
            [
                NoteProblem::UnknownKey { line: 1, key: "gone1999".into() },
                NoteProblem::UnknownKey { line: 2, key: "typo".into() },
            ]
        );
        let text = result.text.expect("the known source is listed");
        assert!(text.starts_with("[Old text](#zn-cite:v1:smith2020;gone1999)\n[@smith2020; @typo]\n"));
        assert!(text.contains("Smith, J. (2020)."), "{text}");
    }

    #[test]
    fn a_note_from_another_library_is_left_alone() {
        let filled = settled("[@smith2020]\n\n{{BIBLIOGRAPHY}}\n", "apa");
        let other = [json!({"key": "OTHER", "citationKey": "other", "itemType": "book", "title": "O"})];
        let runtime = CiteRuntime::new();
        for items in [&other[..], &[]] {
            let result = runtime
                .refresh_note(&filled, &NoteLibrary::new(items), "apa")
                .unwrap();
            assert_eq!(result.text, None);
        }
    }

    #[test]
    fn line_endings_byte_order_mark_and_missing_final_newline_are_kept() {
        let note = "\u{feff}---\r\ntitle: x\r\n---\r\n[@smith2020]\r\n\r\n<!-- ZINC_BIBLIOGRAPHY -->";
        let text = settled(note, "apa");
        assert!(text.starts_with("\u{feff}---\r\ntitle: x\r\n---\r\n[@smith2020]\r\n\r\n<!--"));
        assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
        assert!(text.ends_with(" -->"), "{text:?}");
    }

    #[test]
    fn a_note_can_name_its_own_style() {
        let link = "[x](#zn-cite:v1:smith2020)\n";
        for style in ["zinc-style: ieee", "csl: 'styles/ieee.csl'", "csl: apa.csl\nzinc-style: \"ieee\" # mine"] {
            let text = settled(&format!("---\n{style}\n---\n{link}"), "apa");
            assert!(text.contains("[\\[1\\]](#zn"), "{style}: {text}");
        }
        let unknown = refresh_in(&format!("---\nzinc-style: no-such-style\n---\n{link}"), "apa");
        assert_eq!(unknown.text, None);
        assert_eq!(unknown.problems, [NoteProblem::UnknownStyle("no-such-style".into())]);
    }

    #[test]
    fn a_note_without_zinc_citations_or_a_placeholder_never_changes() {
        for note in ["", "Plain.", "[@smith2020] only\n", "Templates: {{BIBLIOGRAPHY}}\n"] {
            assert_eq!(refresh_in(note, "apa").text, None, "{note}");
        }
    }
}
