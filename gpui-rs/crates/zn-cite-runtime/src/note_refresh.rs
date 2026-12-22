//! Keeps the citations and the reference list of a Markdown note current, inside the note itself.
//!
//! Zinc owns two things in a note, and nothing else in it ever changes:
//! - the visible text of a citation link, `[(Smith, 2024)](<any url>#zn-cite:v1:...)`, which is what
//!   pasting a rich citation into Obsidian gives, and the number Zinc puts into its address,
//!   `#zn-cite:123456:v1:...`. That is a checksum of the text, so a text somebody reworded is
//!   reported and left alone;
//! - the reference list. `{{BIBLIOGRAPHY}}` or `<!-- ZINC_BIBLIOGRAPHY -->` says where it goes. Once
//!   filled it sits between `<!-- ZINC_BIBLIOGRAPHY -->` and `<!-- /ZINC_BIBLIOGRAPHY 1a2b3c4d -->`,
//!   which reading views do not show. The number is a checksum of the list, so a list somebody
//!   edited by hand is reported and left alone instead of being overwritten.
//!
//! Pandoc citations (`[@key]`) are read, for the list and the numbering, and stay as typed.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization as _;

use crate::doc_scanner::{
    LibraryIndex, ScannedCitationItem, markdown_from_html, parse_pandoc_cluster_inner,
};
use crate::universal_cite::{UniversalCiteItem, ZN_CITE_HREF_PREFIX, decode_zn_cite_href};
use crate::{
    CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntime, CiteRuntimeEngine, CiteSessionKey,
};

const LINK_MARK: &str = ZN_CITE_HREF_PREFIX;
const LIST_PLACEHOLDER: &str = "{{BIBLIOGRAPHY}}";
const LIST_START: &str = "ZINC_BIBLIOGRAPHY";
const LIST_END: &str = "/ZINC_BIBLIOGRAPHY";

const MARKDOWN: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_MATH);

/// Longest Pandoc citation, and the most brackets inside one, so stray brackets stay cheap.
const MAX_CLUSTER_BYTES: usize = 2 * 1024;
const MAX_INNER_BRACKETS: usize = 4;
/// A note with more citations than this is generated text, and formatting it takes too long.
const MAX_CITATIONS: usize = 3_000;
const MAX_LISTS: usize = 20;

/// The library a batch of notes is refreshed against, indexed once.
pub struct NoteLibrary<'a> {
    index: LibraryIndex<'a>,
    empty: bool,
    stop: Option<&'a AtomicBool>,
}

impl<'a> NoteLibrary<'a> {
    pub fn new(items: &'a [Value]) -> Self {
        Self {
            index: LibraryIndex::build(items),
            empty: items.is_empty(),
            stop: None,
        }
    }

    /// Have [`CiteRuntime::refresh_note`] give up without a result soon after `stop` is set. A note
    /// with thousands of new citations takes some seconds.
    pub fn until(self, stop: &'a AtomicBool) -> Self {
        Self {
            stop: Some(stop),
            ..self
        }
    }
}

/// Something in a note Zinc left as it is, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteProblem {
    UnknownKey { line: usize, key: String },
    UnknownStyle(String),
    EditedList { line: usize },
    PlaceholderPlace { line: usize },
    Unclosed { line: usize, mark: &'static str },
    UnusualLink { line: usize },
    EditedLink { line: usize },
    ForeignLinkText { line: usize, style: String },
    IndentedRow { line: usize },
    OldLineEndings,
    TooMuch,
    Unsafe,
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
            Self::PlaceholderPlace { line } => write!(
                f,
                "line {line}: the place of the reference list must be a line of its own"
            ),
            Self::Unclosed { line, mark } => write!(
                f,
                "line {line}: \"{mark}\" is never closed, so Zinc leaves what follows alone"
            ),
            Self::UnusualLink { line } => write!(
                f,
                "line {line}: the text of this citation holds other text, so Zinc leaves it alone"
            ),
            Self::EditedLink { line } => write!(
                f,
                "line {line}: the text of this citation was edited by hand, so Zinc leaves it alone"
            ),
            Self::ForeignLinkText { line, style } => write!(
                f,
                "line {line}: the text of this citation is not what Zinc writes in {style}, the style \
                 of this note, so Zinc leaves it alone. Cite again with {style}, or change the style \
                 of the note"
            ),
            Self::IndentedRow { line } => write!(
                f,
                "line {line}: this table row is indented like code, so Zinc leaves its citations alone"
            ),
            Self::OldLineEndings => write!(
                f,
                "some lines end in a way that programs read differently (CR without LF)"
            ),
            Self::TooMuch => write!(
                f,
                "more than {MAX_CITATIONS} citations or {MAX_LISTS} reference lists are not kept up to date"
            ),
            Self::Unsafe => write!(
                f,
                "Zinc cannot tell its citations from your text here, so it leaves the note alone"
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
    is_link: bool,
    /// `None` for a Pandoc citation, and for a link whose text Zinc would not write.
    pub(crate) link: Option<NoteLink>,
    items: Vec<NoteItem>,
}

/// The parts of a citation link that Zinc writes.
pub(crate) struct NoteLink {
    text: Range<usize>,
    /// Where the checksum stands in the address, with its `:`. Empty when there is none.
    slot: Range<usize>,
    sum: Option<u32>,
    shown: ShownText,
}

impl NoteLink {
    pub(crate) fn shown(&self) -> &str {
        &self.shown.look
    }

    /// From the start of the text to the end of the checksum.
    pub(crate) fn range(&self) -> Range<usize> {
        self.text.start..self.slot.end
    }
}

pub(crate) enum LinkEdit {
    UpToDate,
    /// What goes into [`NoteLink::range`].
    Write(String),
    /// The text is no longer the one the checksum was made of.
    Edited,
    /// There is no checksum, and the text is not one Zinc writes for this citation.
    Foreign,
}

/// What Zinc writes for citations that stand on their own, for one document.
pub(crate) type AloneTexts = HashMap<String, Option<String>>;

struct ListSlot {
    span: Range<usize>,
    /// What stands between the two markers and the checksum in the second one, once filled.
    filled: Option<(Range<usize>, Option<u32>)>,
}

#[derive(Default)]
struct NoteScan {
    /// In the order they stand in the note.
    citations: Vec<NoteCitation>,
    lists: Vec<ListSlot>,
    style: Option<String>,
    problems: Vec<NoteProblem>,
}

/// What one edit replaces: the text of a citation link or a reference list, by its position in the
/// [`NoteScan`].
#[derive(Clone, Copy)]
enum Target {
    Link(usize),
    List(usize),
}

impl NoteScan {
    fn range(&self, target: Target) -> Option<Range<usize>> {
        match target {
            Target::Link(at) => Some(self.citations.get(at)?.link.as_ref()?.range()),
            Target::List(at) => Some(self.lists.get(at)?.span.clone()),
        }
    }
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
        let mut scan = scan_note(note);
        let has_links = scan.citations.iter().any(|c| c.is_link);
        let mut out = NoteRefresh {
            maintained: has_links || !scan.lists.is_empty(),
            citations: scan.citations.len(),
            text: None,
            problems: std::mem::take(&mut scan.problems),
        };
        // An empty library is one that is still loading or was opened by mistake.
        if !out.maintained || library.empty {
            return Ok(out);
        }
        if scan.citations.len() > MAX_CITATIONS || scan.lists.len() > MAX_LISTS {
            out.problems.push(NoteProblem::TooMuch);
            return Ok(out);
        }
        let style = scan.style.as_deref().unwrap_or(default_style);
        let Ok(summary) = self.style_summary(style, None) else {
            out.problems
                .push(NoteProblem::UnknownStyle(style.to_owned()));
            return Ok(out);
        };

        let mut clusters: Vec<CiteCluster> = Vec::with_capacity(scan.citations.len());
        // For each cluster, the citation whose link text it replaces.
        let mut links: Vec<Option<usize>> = Vec::with_capacity(scan.citations.len());
        let mut cited: HashSet<String> = HashSet::new();
        let mut cited_values: Vec<Value> = Vec::new();
        let mut unknown = false;
        let mut lines = LineCounter::new(note);
        for (at, citation) in scan.citations.iter().enumerate() {
            let mut items = Vec::with_capacity(citation.items.len());
            let mut complete = true;
            for NoteItem { keys, cite } in &citation.items {
                let found = keys.iter().find_map(|key| library.index.resolve_key(key));
                let Some(found) = found else {
                    complete = false;
                    out.problems.push(NoteProblem::UnknownKey {
                        line: lines.line_at(citation.span.start),
                        key: keys.last().cloned().unwrap_or_default(),
                    });
                    continue;
                };
                if cited.insert(found.item_key.clone()) {
                    cited_values.push(found.value.clone());
                }
                items.push(CiteClusterItem {
                    id: found.item_key.clone(),
                    ..cite.clone()
                });
            }
            unknown |= !complete;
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
            links.push((complete && citation.link.is_some()).then_some(at));
        }
        // Nothing resolves: this is another library, not a note that lost all its sources.
        if clusters.is_empty() && unknown {
            return Ok(out);
        }

        let mut edits: Vec<(Target, String)> = Vec::new();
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
            let mut alone = AloneTexts::new();
            let mut lines = LineCounter::new(note);
            let citations = formatted.citations.unwrap_or_default();
            for ((at, html), cluster) in links.iter().zip(citations).zip(&clusters) {
                if library.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                    return Ok(out);
                }
                let Some(at) = *at else { continue };
                let Some(link) = &scan.citations[at].link else { continue };
                let fresh = note_markdown(&html);
                if fresh.is_empty() {
                    continue;
                }
                let edit = link_edit(note, link, &fresh, || {
                    let shown = link.shown();
                    self.is_shown_alone(shown, style, None, &cited_values, &cluster.items, &mut alone)
                });
                let line = lines.line_at(link.text.start);
                match edit {
                    LinkEdit::UpToDate => {}
                    LinkEdit::Write(text) => edits.push((Target::Link(at), text)),
                    LinkEdit::Edited => out.problems.push(NoteProblem::EditedLink { line }),
                    LinkEdit::Foreign => out.problems.push(NoteProblem::ForeignLinkText {
                        line,
                        style: summary.title.clone(),
                    }),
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
        let mut lines = LineCounter::new(note);
        for (at, slot) in scan.lists.iter().enumerate() {
            match list_edit(note, slot, &entries, eol) {
                ListEdit::UpToDate => {}
                ListEdit::Edited => out.problems.push(NoteProblem::EditedList {
                    line: lines.line_at(slot.span.start),
                }),
                ListEdit::Write(text) => edits.push((Target::List(at), text)),
            }
        }
        if edits.is_empty() {
            return Ok(out);
        }
        out.text = apply_edits(note, &scan, &edits);
        if out.text.is_none() {
            out.problems.push(NoteProblem::Unsafe);
        }
        Ok(out)
    }

    /// Whether `shown` is what Zinc writes for a citation of `items` that stands on its own, as one
    /// pasted from the citation picker does: `[1]` wherever it goes, `(Smith, 2020)` before there is
    /// a 2020b.
    pub(crate) fn is_shown_alone(
        &self,
        shown: &str,
        style: &str,
        locale: Option<&str>,
        values: &[Value],
        items: &[CiteClusterItem],
        alone: &mut AloneTexts,
    ) -> bool {
        let text = alone.entry(format!("{items:?}")).or_insert_with(|| {
            let values: Vec<Value> = values
                .iter()
                .filter(|value| {
                    let key = value.get("key").or_else(|| value.get("id")).and_then(Value::as_str);
                    items.iter().any(|item| key.map(str::trim) == Some(item.id.as_str()))
                })
                .cloned()
                .collect();
            let cluster = CiteCluster {
                id: "alone".to_owned(),
                items: items.to_vec(),
                note_index: None,
                unsorted: false,
            };
            let formatted = self.format_document_once(
                &CiteSessionKey::new("note-refresh-alone", style, locale, CiteOutputFormat::Html),
                CiteRuntimeEngine::CiteprocRs,
                &values,
                &[cluster],
                &[],
                false,
            );
            let html = formatted.ok()?.citations?.into_iter().next()?;
            Some(ShownText::of(&note_markdown(&html)).look)
        });
        text.as_deref().is_some_and(|written| is_same_text(shown, written))
    }
}

/// How `link` in `note` becomes `fresh`, the citation as it should read now. Only a text Zinc wrote
/// is replaced: one its checksum fits or, without a checksum, one equal to `fresh` or to what
/// `is_alone` compares it with.
pub(crate) fn link_edit(
    note: &str,
    link: &NoteLink,
    fresh: &str,
    is_alone: impl FnOnce() -> bool,
) -> LinkEdit {
    let text = &note[link.text.clone()];
    let written = ShownText::of(fresh);
    match link.sum {
        Some(sum) if sum != link_checksum(link.shown()) => return LinkEdit::Edited,
        None if !is_same_text(link.shown(), &written.look) && !is_alone() => {
            return LinkEdit::Foreign;
        }
        _ => {}
    }
    // Emphasis around the whole text is the user's.
    let (theirs, own) = (link.shown.around, written.around);
    let new = if theirs > own {
        let (open, close) = (&text[..theirs], &text[text.len() - theirs..]);
        format!("{open}{}{close}", &fresh[own..fresh.len() - own])
    } else {
        fresh.to_owned()
    };
    if link.sum.is_some() && same_words(text, &new) {
        return LinkEdit::UpToDate;
    }
    // The marks around the text and the ones in it can be read in another way together.
    if ShownText::of(&new).look != written.look {
        return LinkEdit::Edited;
    }
    let address = &note[link.text.end..link.slot.start];
    LinkEdit::Write(format!("{new}{address}{:06}:", link_checksum(&written.look)))
}

/// Whether the text of a link that has no checksum is `written`, a text of Zinc's. An editor that
/// turned a pasted citation into Markdown may have dropped raised and lowered letters.
fn is_same_text(shown: &str, written: &str) -> bool {
    let is_raised = |c: char| RAISED_MARKS.contains(&c);
    shown == written
        || (!shown.contains(is_raised) && written.chars().filter(|&c| !is_raised(c)).eq(shown.chars()))
}

/// The checksum in the address of a citation link, always written with six digits. LibreOffice cuts
/// addresses short when it saves `.docx` files, so it takes no more room than that. One in a million
/// edits by hand passes as Zinc's own text; the note as it was is then still among the originals
/// the watcher keeps.
fn link_checksum(look: &str) -> u32 {
    fnv1a(look.bytes()) % 1_000_000
}

/// Stand for `*`, `**`, `<sup>` and `<sub>` in [`ShownText::look`], each opening and closing.
const EMPHASIS_MARKS: [char; 4] = ['\u{1}', '\u{2}', '\u{3}', '\u{4}'];
const RAISED_MARKS: [char; 4] = ['\u{5}', '\u{6}', '\u{7}', '\u{8}'];

/// The text of a citation link as a reader sees it, whichever way it is escaped.
#[derive(Debug, Default, PartialEq)]
struct ShownText {
    /// Its letters without white space, and marks where a part of it is emphasised.
    look: String,
    /// How many `*` or `_` stand on each side of the whole text. They are not in `look`.
    around: usize,
}

impl ShownText {
    fn of(markdown: &str) -> Self {
        let link = format!("[{markdown}](#)");
        let mut text = Self::default();
        for event in Parser::new_ext(&link, MARKDOWN) {
            text.push(&event);
        }
        text.finish()
    }

    /// Add what the parser says about the inside of the link.
    fn push(&mut self, event: &Event<'_>) {
        let mark = match event {
            Event::Text(text) => return self.look.push_str(text),
            Event::Start(Tag::Emphasis) => EMPHASIS_MARKS[0],
            Event::End(TagEnd::Emphasis) => EMPHASIS_MARKS[1],
            Event::Start(Tag::Strong) => EMPHASIS_MARKS[2],
            Event::End(TagEnd::Strong) => EMPHASIS_MARKS[3],
            Event::InlineHtml(tag) => match &**tag {
                "<sup>" => RAISED_MARKS[0],
                "</sup>" => RAISED_MARKS[1],
                "<sub>" => RAISED_MARKS[2],
                "</sub>" => RAISED_MARKS[3],
                _ => return,
            },
            _ => return,
        };
        self.look.push(mark);
    }

    fn finish(self) -> Self {
        let look: String = self.look.nfc().filter(|c| !c.is_whitespace()).collect();
        let mut inner = look.as_str();
        let mut around = 0;
        while let Some((width, rest)) = without_outer_emphasis(inner) {
            around += width;
            inner = rest;
        }
        Self {
            look: inner.to_owned(),
            around,
        }
    }
}

/// `look` without the emphasis that spans all of it, and how many characters mark that in Markdown.
fn without_outer_emphasis(look: &str) -> Option<(usize, &str)> {
    let [italic, italic_end, bold, bold_end] = EMPHASIS_MARKS;
    let width = match look.chars().next()? {
        c if c == italic => 1,
        c if c == bold => 2,
        _ => return None,
    };
    let mut depth = 0_usize;
    for (at, c) in look.char_indices() {
        if c == italic || c == bold {
            depth += 1;
        } else if c == italic_end || c == bold_end {
            depth -= 1;
            if depth == 0 {
                let end = at + c.len_utf8();
                return (end == look.len()).then(|| (width, &look[1..at]));
            }
        }
    }
    None
}

/// Make `edits` in `note`, then read the result again and check that it has the same citations and
/// lists, that they hold exactly the new text, and that every other byte is the one it was.
fn apply_edits(note: &str, scan: &NoteScan, edits: &[(Target, String)]) -> Option<String> {
    let new = replace_targets(note, scan, edits.iter().map(|(at, text)| (*at, text.as_str())))?;
    let after = scan_note(&new);
    if after.citations.len() != scan.citations.len() || after.lists.len() != scan.lists.len() {
        return None;
    }
    let mut old = Vec::with_capacity(edits.len());
    for (target, text) in edits {
        if new[after.range(*target)?] != **text {
            return None;
        }
        match target {
            Target::Link(at) => {
                let link = after.citations[*at].link.as_ref()?;
                if link.sum != Some(link_checksum(link.shown())) {
                    return None;
                }
            }
            Target::List(at) if text.contains(LIST_END) => {
                let (body, sum) = after.lists[*at].filled.as_ref()?;
                if *sum != Some(checksum([&new[body.clone()]])) {
                    return None;
                }
            }
            Target::List(_) => {}
        }
        old.push((*target, &note[scan.range(*target)?]));
    }
    let restored = replace_targets(&new, &after, old.into_iter())?;
    (restored == note).then_some(new)
}

fn replace_targets<'t>(
    note: &str,
    scan: &NoteScan,
    edits: impl Iterator<Item = (Target, &'t str)>,
) -> Option<String> {
    let mut edits = edits
        .map(|(target, text)| Some((scan.range(target)?, text)))
        .collect::<Option<Vec<_>>>()?;
    edits.sort_unstable_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(note.len() + 1024);
    let mut at = 0;
    for (range, text) in edits {
        out.push_str(note.get(at..range.start)?);
        out.push_str(text);
        at = range.end;
    }
    out.push_str(note.get(at..)?);
    Some(out)
}

/// Line numbers for positions that only go forward.
struct LineCounter<'d> {
    doc: &'d [u8],
    at: usize,
    line: usize,
}

impl<'d> LineCounter<'d> {
    fn new(doc: &'d str) -> Self {
        Self {
            doc: doc.as_bytes(),
            at: 0,
            line: 1,
        }
    }

    fn line_at(&mut self, position: usize) -> usize {
        let passed = &self.doc[self.at..position.max(self.at)];
        self.line += passed.iter().filter(|&&b| b == b'\n').count();
        self.at += passed.len();
        self.line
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
    let lead = note[line_start..slot.span.start].trim_start_matches('\u{feff}');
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
    ListEdit::Write(text)
}

/// FNV-1a over everything but white space and quote marks, which editors move around.
fn checksum<'t>(texts: impl IntoIterator<Item = &'t str>) -> u32 {
    let bytes = texts.into_iter().flat_map(str::bytes);
    fnv1a(bytes.filter(|byte| !byte.is_ascii_whitespace() && *byte != b'>'))
}

fn fnv1a(bytes: impl Iterator<Item = u8>) -> u32 {
    bytes.fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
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
                '\\' | '*' | '_' | '`' | '[' | ']' | '$' | '|' | '~' => true,
                '=' | '%' => next == Some(ch) || before == Some(ch),
                '#' => {
                    before.is_none_or(char::is_whitespace) && next.is_some_and(char::is_alphanumeric)
                }
                _ => false,
            };
            match ch {
                // Not `\<`, which would leave a `<!--` for other programs to trip over.
                '<' => out.push_str("&lt;"),
                '&' if starts_entity(rest) => out.push_str("&amp;"),
                _ => {
                    if special {
                        out.push('\\');
                    }
                    out.push(ch);
                }
            }
        }
        before = Some(ch);
    }
}

/// Whether `text` starts like `&lt;` or `&#60;`, which Markdown would show as another character.
fn starts_entity(text: &str) -> bool {
    let name = text[1..].trim_start_matches(|c: char| c == '#' || c.is_ascii_alphanumeric());
    name.starts_with(';') && text.len() - name.len() > 1
}

/// The citation links of `doc`, for the scanner that exports a formatted copy.
pub(crate) fn citation_links(doc: &str) -> Vec<(NoteCitation, Vec<ScannedCitationItem>)> {
    if !doc.contains(LINK_MARK) {
        return Vec::new();
    }
    scan_note(doc)
        .citations
        .into_iter()
        .filter(|citation| citation.is_link)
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

/// A comment in the HTML of a note.
struct Comment {
    span: Range<usize>,
    text: String,
}

/// A `[` that is still open, with how many pairs of brackets it holds so far.
struct OpenBracket {
    at: usize,
    pairs: usize,
}

struct OpenLink {
    address: String,
    shown: ShownText,
    /// Where the last thing inside the link ends.
    content_end: usize,
    /// The text is more than Zinc would write: several lines, code, tags, or brackets that are not
    /// escaped, as when a stray `[` further up opened the link.
    is_unusual: bool,
}

/// Collects what matters to Zinc from the events of the Markdown parser. Every range is one of
/// `doc`.
struct Reader<'d> {
    doc: &'d str,
    citations: Vec<NoteCitation>,
    comments: Vec<Comment>,
    placeholders: Vec<Range<usize>>,
    /// Code and HTML: nothing in there is Obsidian's syntax.
    code: Vec<Range<usize>>,
    brackets: Vec<OpenBracket>,
    link: Option<OpenLink>,
    /// Where citation links with unusual text start.
    unusual: Vec<usize>,
    /// The column of the table's first row, and later rows that some programs read as code.
    table_column: usize,
    unsure_rows: Vec<Range<usize>>,
    /// How many images are open. Their text is not shown as text.
    images: usize,
    in_code_block: bool,
    /// Where a comment opened that has not ended on its line.
    open_comment: Option<usize>,
    /// The tag that shows what follows as code, such as `</code`, until it closes.
    raw_html: Option<String>,
}

impl Reader<'_> {
    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        if let Some(link) = &mut self.link
            && !matches!(event, Event::End(TagEnd::Link))
        {
            link.content_end = link.content_end.max(range.end);
            let text = &self.doc[range.clone()];
            link.shown.push(&event);
            link.is_unusual |= match &event {
                Event::Text(_) => {
                    let escaped = self.doc[..range.start].ends_with('\\');
                    text[usize::from(escaped && !text.is_empty() && text.is_char_boundary(1))..]
                        .contains(['[', ']'])
                }
                Event::Start(Tag::Emphasis | Tag::Strong)
                | Event::End(TagEnd::Emphasis | TagEnd::Strong) => false,
                Event::InlineHtml(_) => !["<sup>", "</sup>", "<sub>", "</sub>"].contains(&text),
                _ => true,
            };
        }
        match event {
            Event::Text(_) if self.in_code_block => self.code.push(range),
            Event::Text(_) => self.text(range),
            Event::Code(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {
                self.brackets.clear();
                if matches!(event, Event::Code(_)) {
                    self.code.push(range);
                }
            }
            Event::Html(_) | Event::InlineHtml(_) => {
                self.brackets.clear();
                self.html(range);
            }
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag, range),
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Emphasis | Tag::Strong | Tag::Strikethrough => {}
            Tag::Link {
                link_type: LinkType::Inline,
                dest_url,
                ..
            } => {
                self.brackets.clear();
                self.link = Some(OpenLink {
                    address: dest_url.into_string(),
                    shown: ShownText::default(),
                    content_end: range.start + 1,
                    is_unusual: false,
                });
            }
            Tag::Link { .. } => self.brackets.clear(),
            Tag::Image { .. } => {
                self.brackets.clear();
                self.images += 1;
            }
            Tag::CodeBlock(_) => {
                self.new_block();
                self.in_code_block = true;
            }
            Tag::TableHead => {
                self.new_block();
                self.table_column = column_at(self.doc, range.start);
            }
            Tag::TableRow => {
                self.new_block();
                // For some programs such a line ends the table and is code. The table itself can be
                // indented by up to three spaces more than what it stands in.
                let column = column_at(self.doc, range.start);
                if column >= 4 && column > self.table_column {
                    self.unsure_rows.push(range);
                }
            }
            _ => self.new_block(),
        }
    }

    fn end(&mut self, tag: TagEnd, range: Range<usize>) {
        match tag {
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {}
            TagEnd::Link => {
                self.brackets.clear();
                if let Some(link) = self.link.take() {
                    self.link(link, range);
                }
            }
            TagEnd::Image => self.images = self.images.saturating_sub(1),
            TagEnd::CodeBlock => self.in_code_block = false,
            _ => self.new_block(),
        }
    }

    fn new_block(&mut self) {
        self.brackets.clear();
        self.raw_html = None;
        self.open_comment = None;
    }

    fn is_shown_as_text(&self) -> bool {
        self.images == 0 && self.raw_html.is_none()
    }

    fn link(&mut self, link: OpenLink, range: Range<usize>) {
        if !link.address.contains(LINK_MARK) || !self.is_shown_as_text() {
            return;
        }
        let Some(items) = decode_zn_cite_href(&link.address) else {
            return;
        };
        // The text ends at the bracket after its last part. Anything else there is unexpected.
        let rest = &self.doc[link.content_end..range.end];
        let end = link.content_end + (rest.len() - rest.trim_start().len());
        if !self.doc[end..].starts_with("](") {
            return;
        }
        let text = range.start + 1..end;
        let is_plain = !link.is_unusual && self.doc[text.clone()].trim() == &self.doc[text.clone()];
        let slot = checksum_slot(self.doc, end + 2..range.end).filter(|_| is_plain);
        let parts = slot.map(|(slot, sum)| NoteLink {
            text,
            slot,
            sum,
            shown: link.shown.finish(),
        });
        if parts.is_none() {
            self.unusual.push(range.start);
        }
        self.citations.push(NoteCitation {
            is_link: true,
            link: parts,
            span: range,
            items: items.iter().map(link_item).collect(),
        });
    }

    /// Look for Pandoc citations and the placeholder in ordinary text.
    fn text(&mut self, range: Range<usize>) {
        if self.link.is_some() || !self.is_shown_as_text() {
            return;
        }
        let text = &self.doc[range.clone()];
        for (at, _) in text.match_indices(LIST_PLACEHOLDER) {
            let at = range.start + at;
            self.placeholders.push(at..at + LIST_PLACEHOLDER.len());
        }
        let bytes = self.doc.as_bytes();
        for at in range.clone() {
            // The parser leaves the backslash of `\[` out of the text.
            let escaped = at == range.start && at > 0 && bytes[at - 1] == b'\\';
            match bytes[at] {
                b'[' if !escaped => self.brackets.push(OpenBracket { at, pairs: 0 }),
                b']' if !escaped => self.close_bracket(at),
                _ => {}
            }
        }
    }

    fn close_bracket(&mut self, end: usize) {
        let Some(open) = self.brackets.pop() else {
            return;
        };
        if let Some(outer) = self.brackets.last_mut() {
            outer.pairs += 1 + open.pairs;
        }
        let inner = &self.doc[open.at + 1..end];
        if open.pairs > MAX_INNER_BRACKETS
            || inner.len() > MAX_CLUSTER_BYTES
            || !inner.contains('@')
            || self.doc[end + 1..].starts_with('(')
        {
            return;
        }
        if let Some(items) = parse_pandoc_cluster_inner(inner) {
            // This one holds what was read inside it.
            while self.citations.last().is_some_and(|c| c.span.start > open.at) {
                self.citations.pop();
            }
            self.citations.push(NoteCitation {
                span: open.at..end + 1,
                is_link: false,
                link: None,
                items: items.into_iter().map(pandoc_item).collect(),
            });
        }
    }

    /// Read a line of an HTML block or one tag or comment in text.
    fn html(&mut self, range: Range<usize>) {
        let line = &self.doc[range.clone()];
        let mut at = 0;
        loop {
            let start = match self.open_comment.take() {
                Some(start) => start,
                None => match line[at..].find("<!--") {
                    Some(found) => {
                        at += found + 4;
                        range.start + at - 4
                    }
                    None => break,
                },
            };
            let Some(found) = line[at..].find("-->") else {
                self.open_comment = Some(start);
                break;
            };
            at += found + 3;
            let span = start..range.start + at;
            self.comments.push(Comment {
                text: self.doc[span.start + 4..(span.end - 3).max(span.start + 4)]
                    .trim()
                    .to_owned(),
                span,
            });
        }
        let tag = line.trim_start().to_ascii_lowercase();
        match &self.raw_html {
            Some(close) if tag.starts_with(close.as_str()) => self.raw_html = None,
            Some(_) => {}
            None => {
                self.raw_html = ["code", "pre", "kbd", "samp", "script", "style", "textarea"]
                    .into_iter()
                    .find(|name| {
                        tag.strip_prefix('<')
                            .and_then(|tag| tag.strip_prefix(name))
                            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()))
                    })
                    .map(|name| format!("</{name}"));
            }
        }
        self.code.push(range);
    }
}

/// Where the checksum of a citation link goes, and the one that is there. `None` when the address is
/// written in a way that has no such place, with its marks escaped.
fn checksum_slot(doc: &str, address: Range<usize>) -> Option<(Range<usize>, Option<u32>)> {
    let start = address.start + doc[address.clone()].find(LINK_MARK)? + LINK_MARK.len();
    let rest = &doc[start..address.end];
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let len = if digits == 0 { 0 } else { digits + 1 };
    rest.get(len..)?.strip_prefix("v1:")?;
    let sum = (digits == 6).then(|| rest[..digits].parse().ok()).flatten();
    Some((start..start + len, sum))
}

fn scan_note(doc: &str) -> NoteScan {
    let mut scan = NoteScan::default();
    // Obsidian starts a line there and the parser does not, so code could look like text.
    if doc.split("\r\n").any(|part| part.contains('\r')) {
        scan.problems.push(NoteProblem::OldLineEndings);
        return scan;
    }
    let mut body = if doc.starts_with('\u{feff}') { 3 } else { 0 };
    match front_matter(doc, body) {
        FrontMatter::None => {}
        FrontMatter::Closed { end, style } => {
            body = end;
            scan.style = style;
        }
        FrontMatter::Unclosed => {
            scan.problems.push(NoteProblem::Unclosed {
                line: 1,
                mark: "---",
            });
            return scan;
        }
    }
    let mut reader = Reader {
        doc,
        citations: Vec::new(),
        comments: Vec::new(),
        placeholders: Vec::new(),
        code: Vec::new(),
        brackets: Vec::new(),
        link: None,
        unusual: Vec::new(),
        table_column: 0,
        unsure_rows: Vec::new(),
        images: 0,
        in_code_block: false,
        open_comment: None,
        raw_html: None,
    };
    for (event, range) in Parser::new_ext(&doc[body..], MARKDOWN).into_offset_iter() {
        reader.event(event, body + range.start..body + range.end);
    }
    let Reader {
        mut citations,
        comments,
        placeholders,
        code,
        unusual,
        unsure_rows,
        ..
    } = reader;

    let obsidian = ObsidianSyntax::read(doc, body, &code);
    // Is any of these where it can be shown and changed?
    let unsure_row = |span: &Range<usize>| {
        let next = unsure_rows.partition_point(|row| row.end <= span.start);
        unsure_rows.get(next).filter(|row| row.start < span.end)
    };
    let is_free = |span: &Range<usize>| !obsidian.touches(span) && unsure_row(span).is_none();
    let mut lines = LineCounter::new(doc);

    // The list is filled when its end marker comes before any other start marker.
    let mut markers = comments
        .iter()
        .filter(|c| c.text == LIST_START || c.text.starts_with(LIST_END))
        .filter(|c| is_free(&c.span))
        .peekable();
    let mut misplaced = Vec::new();
    while let Some(start) = markers.next() {
        if start.text != LIST_START {
            continue;
        }
        if !is_alone_on_line(doc, &start.span) {
            misplaced.push(start.span.start);
            continue;
        }
        let end = markers.next_if(|c| c.text != LIST_START && is_alone_on_line(doc, &c.span));
        scan.lists.push(match end {
            Some(end) => ListSlot {
                span: start.span.start..end.span.end,
                filled: Some((
                    start.span.end..end.span.start,
                    u32::from_str_radix(end.text[LIST_END.len()..].trim(), 16).ok(),
                )),
            },
            None => ListSlot {
                span: start.span.clone(),
                filled: None,
            },
        });
    }
    let markers_end = scan.lists.len();
    for span in placeholders.into_iter().filter(|span| is_free(span)) {
        let lists = &scan.lists[..markers_end];
        let next = lists.partition_point(|list| list.span.end <= span.start);
        if lists.get(next).is_some_and(|list| list.span.start < span.end) {
            continue;
        }
        if is_alone_on_line(doc, &span) {
            scan.lists.push(ListSlot { span, filled: None });
        } else {
            misplaced.push(span.start);
        }
    }
    scan.lists.sort_unstable_by_key(|list| list.span.start);
    misplaced.sort_unstable();
    for at in misplaced {
        scan.problems.push(NoteProblem::PlaceholderPlace {
            line: lines.line_at(at),
        });
    }

    citations.sort_unstable_by_key(|c| c.span.start);
    let hidden = citations.iter().any(|c| !is_free(&c.span))
        || comments
            .iter()
            .any(|c| c.text == LIST_START && !is_free(&c.span));
    if hidden && let Some((at, mark)) = obsidian.unclosed {
        scan.problems.push(NoteProblem::Unclosed {
            line: LineCounter::new(doc).line_at(at),
            mark,
        });
    }
    let mut skipped: Vec<usize> = citations
        .iter()
        .filter_map(|citation| Some(unsure_row(&citation.span)?.start))
        .collect();
    skipped.dedup();
    let mut lines = LineCounter::new(doc);
    for at in skipped {
        scan.problems.push(NoteProblem::IndentedRow {
            line: lines.line_at(at),
        });
    }
    let mut lists = scan.lists.iter().peekable();
    citations.retain(|citation| {
        while lists.next_if(|list| list.span.end <= citation.span.start).is_some() {}
        let in_list = lists
            .peek()
            .is_some_and(|list| list.span.start < citation.span.end);
        !in_list && is_free(&citation.span)
    });
    let mut lines = LineCounter::new(doc);
    for at in unusual {
        if citations.binary_search_by_key(&at, |c| c.span.start).is_ok() {
            scan.problems.push(NoteProblem::UnusualLink {
                line: lines.line_at(at),
            });
        }
    }
    scan.citations = citations;
    scan
}

/// The column of the first character after white space at `at`, with tab stops every four columns.
fn column_at(doc: &str, at: usize) -> usize {
    let line = &doc[doc[..at].rfind('\n').map_or(0, |end| end + 1)..];
    let before = at - (doc.len() - line.len());
    let mut column = 0;
    for (at, c) in line.char_indices() {
        match c {
            '\t' => column += 4 - column % 4,
            ' ' => column += 1,
            _ if at >= before => break,
            _ => column += 1,
        }
    }
    column
}

/// Whether nothing but quote marks and white space stands on the line of `span`.
fn is_alone_on_line(doc: &str, span: &Range<usize>) -> bool {
    let before = doc[..span.start].trim_end_matches(['>', ' ', '\t']);
    let after = doc[span.end..].trim_start_matches([' ', '\t', '\r']);
    (before.is_empty() || before == "\u{feff}" || before.ends_with('\n'))
        && (after.is_empty() || after.starts_with('\n'))
}

/// What Obsidian reads differently from Markdown: comments (`%% %%`), math blocks that hold blank
/// lines, and `[[wikilinks]]` and embeds.
struct ObsidianSyntax {
    /// In order, without overlaps.
    ranges: Vec<Range<usize>>,
    /// A comment or math block that is never closed goes on to the end of the note.
    unclosed: Option<(usize, &'static str)>,
}

impl ObsidianSyntax {
    fn read(doc: &str, start: usize, code: &[Range<usize>]) -> Self {
        let bytes = doc.as_bytes();
        let mut ranges = Vec::new();
        let mut open: Option<(usize, &'static str)> = None;
        let mut code = code.iter().peekable();
        // No `]]` follows before this position.
        let mut no_wikilink_before = start;
        let mut i = start;
        while i < bytes.len() {
            while let Some(range) = code.next_if(|range| range.start <= i) {
                i = i.max(range.end);
            }
            let Some(&byte) = bytes.get(i) else { break };
            let pair = bytes.get(i + 1) == Some(&byte);
            match (byte, open) {
                (b'\\', None) => i += 2,
                (b'%' | b'$', None) if pair => {
                    open = Some((i, if byte == b'%' { "%%" } else { "$$" }));
                    i += 2;
                }
                (b'%' | b'$', Some((from, mark))) if pair && mark.as_bytes()[0] == byte => {
                    i += 2;
                    ranges.push(from..i);
                    open = None;
                }
                (b'[', None) if pair && i >= no_wikilink_before => {
                    let line = doc[i..].find('\n').map_or(doc.len(), |at| i + at);
                    match doc[i..line].find("]]") {
                        Some(at) => {
                            ranges.push(i..i + at + 2);
                            i += at + 2;
                        }
                        None => {
                            no_wikilink_before = line;
                            i += 2;
                        }
                    }
                }
                _ => i += 1,
            }
        }
        if let Some((from, _)) = open {
            ranges.push(from..doc.len());
        }
        Self {
            ranges,
            unclosed: open,
        }
    }

    fn touches(&self, span: &Range<usize>) -> bool {
        let next = self.ranges.partition_point(|range| range.end <= span.start);
        self.ranges
            .get(next)
            .is_some_and(|range| range.start < span.end)
    }
}

/// The YAML properties that open a note.
enum FrontMatter {
    None,
    /// Where they end, and the citation style they name.
    Closed { end: usize, style: Option<String> },
    Unclosed,
}

fn front_matter(doc: &str, start: usize) -> FrontMatter {
    let mut lines = doc[start..].split_inclusive('\n');
    let Some(first) = lines.next().filter(|line| line.trim_end() == "---") else {
        return FrontMatter::None;
    };
    let mut end = start + first.len();
    let mut style = None;
    let mut csl = None;
    for line in lines {
        end += line.len();
        let line = line.trim_end();
        if line == "---" || line == "..." {
            return FrontMatter::Closed {
                end,
                style: style.or(csl),
            };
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
    FrontMatter::Unclosed
}

fn yaml_text(value: &str) -> Option<&str> {
    let value = value.trim();
    let quoted = ['"', '\'']
        .iter()
        .find_map(|&quote| value.strip_prefix(quote)?.split(quote).next());
    let value = quoted.unwrap_or_else(|| value.split(" #").next().unwrap_or("").trim_end());
    (!value.is_empty() && !value.starts_with('#')).then_some(value)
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
        let note = "See [old](https://x.org/a_(b)#zn-cite:751766:v1:smith2020|id=SMITH20A|loc=12 \"t\") \
                    and [other](https://x.org) and [@jones2021].\n";
        assert_eq!(
            settled(note, "apa"),
            "See [(Smith, 2020, p. 12)](https://x.org/a_(b)#zn-cite:616630:v1:smith2020|id=SMITH20A|loc=12 \"t\") \
             and [other](https://x.org) and [@jones2021].\n"
        );
    }

    #[test]
    fn numeric_citations_follow_the_order_in_the_note_and_never_become_wikilinks() {
        let note = "[@jones2021] then [x](#zn-cite:442695:v1:smith2020), [\\[1\\]](#zn-cite:202788:v1:jones2021).\n";
        let text = settled(note, "ieee");
        assert_eq!(
            text,
            "[@jones2021] then [\\[2\\]](#zn-cite:761503:v1:smith2020), [\\[1\\]](#zn-cite:202788:v1:jones2021).\n"
        );
    }

    /// The number in front of `v1:` in the only citation link of `note`.
    fn sum_in(note: &str) -> &str {
        &note[note.find("#zn-cite:").unwrap() + 9..][..7]
    }

    #[test]
    fn a_reworded_citation_is_kept_through_every_kind_of_refresh() {
        let mut library_items = library();
        library_items[0]["date"] = json!("2019");
        let runtime = CiteRuntime::new();
        let text = settled("[(Smith, 2020)](#zn-cite:v1:smith2020)\n", "apa");
        for words in [
            "Smith's group, which I think is wrong", "(Smith, 2021)", "(Smith & al., 2020)", "see (Smith, 2020)",
            "(Smith, > 2020)", ">>(Smith, 2020)>", "(**Smith**, 2020)", "(*Smith*, 2020)", "**(Smith,** **2020)**",
            "**(Smith, *2020*)**", "(Smith, <sub>2020</sub>)", "<sup>(Smith, 2020)</sup>", "(Smith, 2020)<sup></sup>",
            "(Smith, 2020)\u{200b}",
        ] {
            let mine = text.replace("(Smith, 2020)", words);
            for style in ["apa", "ieee"] {
                let same = refresh_in(&mine, style);
                assert_eq!((same.text, same.problems), (None, vec![NoteProblem::EditedLink { line: 1 }]));
            }
            let corrected = runtime.refresh_note(&mine, &NoteLibrary::new(&library_items), "apa").unwrap();
            assert_eq!(corrected.text, None);
        }
        // Its source still counts.
        let note = format!("{}[@jones2021]\n[\\[1\\]](#zn-cite:v1:jones2021)\n{{{{BIBLIOGRAPHY}}}}\n", text.replace("2020)]", "I say]"));
        let listed = refresh_in(&note, "ieee").text.unwrap();
        assert!(listed.contains("[\\[2\\]](#zn") && listed.contains("Hepatic"), "{listed}");
    }

    #[test]
    fn an_untouched_citation_follows_a_new_style_and_a_corrected_item() {
        let runtime = CiteRuntime::new();
        let mut note = settled("[(Smith, 2020)](#zn-cite:v1:smith2020)\n", "apa");
        for style in ["ieee", "nature", "chicago-note-bibliography", "vancouver", "apa"] {
            let new = settled(&note, style);
            assert_ne!(sum_in(&new), sum_in(&note), "{style}");
            note = new;
        }
        let mut items = library();
        items[0]["date"] = json!("2019");
        let corrected = runtime.refresh_note(&note, &NoteLibrary::new(&items), "apa").unwrap();
        assert!(corrected.text.unwrap().starts_with("[(Smith, 2019)](#zn-cite:"));
    }

    #[test]
    fn emphasis_and_escapes_are_not_an_edit_and_emphasis_around_the_text_stays() {
        let sum = sum_in(&settled("[(Smith, 2020)](#zn-cite:v1:smith2020)\n", "apa")).to_owned();
        for (written, kept) in [
            ("**(Smith, 2020)**", "**"),
            ("*(Smith, 2020)*", "*"),
            ("__(Smith, 2020)__", "__"),
            ("***(Smith, 2020)***", "***"),
            ("**_(Smith, 2020)_**", "**_"),
            ("\\(Smith, 2020\\)", ""),
            ("&#40;Smith,&nbsp;2020)", ""),
        ] {
            let note = format!("[{written}](#zn-cite:{sum}v1:smith2020)\n");
            assert_eq!(refresh_in(&note, "apa").problems, []);
            let new = settled(&note, "ieee");
            let end: String = kept.chars().rev().collect();
            assert!(new.starts_with(&format!("[{kept}\\[1\\]{end}](#zn-cite:")), "{new}");
        }
        // The same letters in another way of writing them.
        assert_eq!(ShownText::of("Mu\u{308}ller \\[1\\]"), ShownText::of("M\u{fc}ller  \\[1\\]"));
        assert_ne!(ShownText::of("(Smith, 2020)"), ShownText::of("(Smith, 2020a)"));
    }

    #[test]
    fn a_pasted_citation_is_refreshed_from_what_zinc_writes_for_it_alone() {
        // `[1]` pasted as the fifth source.
        let mut items = library();
        for n in 1..=3 {
            items.push(json!({"key": format!("K{n}"), "citationKey": format!("k{n}"), "itemType": "book", "title": "B"}));
        }
        let runtime = CiteRuntime::new();
        let refresh = |note: &str, items: &[Value], style: &str| {
            let result = runtime.refresh_note(note, &NoteLibrary::new(items), style).unwrap();
            if let Some(text) = &result.text {
                assert_eq!(runtime.refresh_note(text, &NoteLibrary::new(items), style).unwrap().text, None);
            }
            result
        };
        let before = "[@k1; @k2; @k3; @jones2021]";
        for (pasted, fresh) in [
            ("[\\[1\\]](#zn-cite:v1:smith2020)", "[\\[5\\]](#zn-cite:"),
            ("[**\\[1\\]**](#zn-cite:v1:smith2020)", "[**\\[5\\]**](#zn-cite:"),
            ("[see \\[1, p. 12\\], too](#zn-cite:v1:smith2020%7Cloc=12%7Cpre=see%7Csuf=, too)", ""),
        ] {
            let pasted = pasted.replace("=, too", "=%2C%20too");
            let result = refresh(&format!("{before} {pasted}\n"), &items, "ieee");
            let text = result.text.unwrap_or_else(|| panic!("{pasted}: {:?}", result.problems));
            assert!(text.contains(fresh) && text.contains('5'), "{text}");
        }
        for reworded in ["[\\[1\\] again](#zn-cite:v1:smith2020)", "[\\[2\\]](#zn-cite:v1:smith2020)", "[(Smith, 2020)](#zn-cite:v1:smith2020)"] {
            let result = refresh(&format!("{before} {reworded}\n"), &items, "ieee");
            assert_eq!(result.text, None, "{reworded}");
            let [problem @ NoteProblem::ForeignLinkText { line: 1, .. }] = &result.problems[..] else {
                panic!("{:?}", result.problems);
            };
            let problem = problem.to_string();
            assert!(problem.contains("IEEE") && problem.contains("change the style"), "{problem}");
        }
        // A second work of the same year appears.
        items.push(json!({
            "key": "SMITH20B", "citationKey": "smith2020b", "itemType": "journalArticle", "title": "Zoology",
            "creators": [{"creatorType": "author", "firstName": "Jane", "lastName": "Smith"}], "date": "2020"
        }));
        let both = "[(Smith, 2020)](#zn-cite:v1:smith2020) [(Smith, 2020)](#zn-cite:v1:smith2020b)\n";
        let text = refresh(both, &items, "apa").text.unwrap();
        assert!(text.contains("[(Smith, 2020a)](#zn") && text.contains("[(Smith, 2020b)](#zn"), "{text}");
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
        let link = "[x](#zn-cite:442695:v1:smith2020)";
        for untouched in [
            format!("---\ntitle: \"{link}\"\nnote: {{{{BIBLIOGRAPHY}}}}\n---\n"),
            format!("```md\n{link}\n{{{{BIBLIOGRAPHY}}}}\n```\n"),
            format!("> [!tip]\n> ~~~\n> {link}\n> ~~~\n"),
            format!("- item\n\n  ```\n  {link}\n  ```\n"),
            format!("text\n\n    {link}\n\n    {{{{BIBLIOGRAPHY}}}}\n"),
            format!("`{link}` and `` ` {link} ``\n"),
            format!("$a_{{{link}}}$ and\n\n$$\n{link}\n\n$$\n"),
            format!("[[Note {link}]] ![[Pic {link}]] ![alt](#zn-cite:432284:v1:smith2020)\n"),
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
    fn fences_that_open_on_a_list_or_quote_line_are_code_until_their_end() {
        let link = "[x](#zn-cite:442695:v1:smith2020)";
        let fresh = "[(Smith, 2020)](#zn-cite:427161:v1:smith2020)";
        for code in [
            format!("1. ```md\n   {link}\n   ```\n"),
            format!("- ~~~\n  {link}\n\n  {link}\n  ~~~\n"),
            format!("> ```\n> {link}\n> ```\n"),
            format!("- > ```\n  > {link}\n  > ```\n"),
            format!("10. > - ```\n    >   {link}\n    >   ```\n"),
            format!("> 1. ~~~~\n>    ~~~\n>    {link}\n>    ~~~~\n"),
            format!("- [ ] task\n- ```\n  {link}\n  ```\n"),
            format!("1. ```md\n   a\n\n   {link}\n   ```\n"),
            format!("- ```sh\n  ls\n  ```\n\nText\n\n```\n{link}\n```\n"),
            format!("```md\n> ```\n{link}\n```\n"),
            format!("```md\n    ```\n{link}\n```\n"),
            format!("- item\n# Heading\n\n    {link}\n"),
            format!("# Heading\n    {link}\n"),
            // Never closed.
            format!("~~~\n{link}\n"),
            format!("-     {link}\n"),
            format!("* * *\ntext\n\n    {link}\n"),
            format!("- item\n\n# Heading\n\n    {link}\n"),
        ] {
            let note = format!("{link}\n\n{code}");
            assert_eq!(refresh_in(&note, "apa").text, Some(format!("{fresh}\n\n{code}")));
        }
        // What follows a closed fence is read again.
        for code in [
            "1. ```md\n   code\n   ```\n\n",
            "- ~~~\n  code\n  ~~~\n- ",
            "> ```\n> code\n> ```\n> ",
            "> ```\n> an unclosed fence ends with the quote\n\n",
            "-   wide item\n\n    ",
        ] {
            assert_eq!(settled(&format!("{code}{link}\n"), "apa"), format!("{code}{fresh}\n"));
        }
    }

    #[test]
    fn text_that_only_looks_like_a_citation_link_is_kept() {
        for note in [
            "Between [ and `](#zn-cite:v1:smith2020)` is my text.\n",
            "[a `b](#zn-cite:v1:smith2020)` c\n",
            "[a <b title=\"](#zn-cite:087737:v1:smith2020)\"> c\n",
            "[[1]](#zn-cite:v1:smith2020)\n",
            "[[Note]] [[a|[x](#zn-cite:442695:v1:smith2020)]]\n",
            "[x] (#zn-cite:v1:smith2020)\n",
            "[x][ref]\n\n[ref]: #zn-cite:v1:smith2020\n",
            "%% never closed\n\n[x](#zn-cite:442695:v1:smith2020)\n",
            "$$ never closed\n\n[x](#zn-cite:442695:v1:smith2020)\n",
            "---\ntitle: never closed\n\n[x](#zn-cite:442695:v1:smith2020)\n",
        ] {
            assert_eq!(refresh_in(note, "apa").text, None, "{note}");
        }
        for (note, mark) in [("%% a\n[x](#zn-cite:442695:v1:smith2020)\n", "%%"), ("---\n[x](#zn-cite:442695:v1:a)\n", "---")] {
            let problems = refresh_in(note, "apa").problems;
            assert_eq!(problems, [NoteProblem::Unclosed { line: 1, mark }]);
        }
    }

    #[test]
    fn a_note_with_old_mac_line_endings_is_left_alone() {
        let result = refresh_in("```\r[x](#zn-cite:442695:v1:smith2020)\r```\r", "apa");
        assert_eq!((result.text, result.problems), (None, vec![NoteProblem::OldLineEndings]));
    }

    #[test]
    fn link_text_that_zinc_would_not_write_is_reported_and_kept() {
        for text in [
            "a [b] c",
            " a stray opening bracket and \\[1\\]",
            "two\nlines",
            "with `code`",
            "with <b>tags</b>",
            "with ![image](a.png)",
            "with $math$",
        ] {
            let note = format!("[{text}](#zn-cite:v1:smith2020)\n\n{{{{BIBLIOGRAPHY}}}}\n");
            let result = refresh_in(&note, "apa");
            let new = result.text.expect("the source is still listed");
            assert!(new.starts_with(&format!("[{text}](#zn")) && new.contains("Hepatic"), "{new}");
            assert_eq!(result.problems, [NoteProblem::UnusualLink { line: 1 }], "{text}");
        }
        assert_eq!(
            settled("[a *b* **c**<sup>1</sup> \\[2\\]](#zn-cite:268383:v1:smith2020)\n", "apa"),
            "[(Smith, 2020)](#zn-cite:427161:v1:smith2020)\n"
        );
    }

    #[test]
    fn the_placeholder_counts_only_on_a_line_of_its_own() {
        for line in [
            "Refs: {{BIBLIOGRAPHY}}",
            "{{BIBLIOGRAPHY}} end",
            "| {{BIBLIOGRAPHY}} | b |\n|---|---|",
            "# {{BIBLIOGRAPHY}}",
            "- {{BIBLIOGRAPHY}}",
            "Refs: <!-- ZINC_BIBLIOGRAPHY -->",
        ] {
            let result = refresh_in(&format!("[@smith2020]\n\n{line}\n"), "apa");
            assert_eq!(result.text, None, "{line}");
            assert_eq!(result.problems, [NoteProblem::PlaceholderPlace { line: 3 }], "{line}");
        }
    }

    #[test]
    fn a_title_that_looks_like_markup_does_not_break_the_list() {
        let items = [json!({
            "key": "ODD", "citationKey": "odd", "itemType": "book", "date": "2020",
            "title": "Parsing &lt;!-- comments --> &amp;lt; `code` [@smith2020] {{BIBLIOGRAPHY}} $$ %% [[x]] # <pre>",
            "creators": [{"creatorType": "author", "firstName": "A", "lastName": "<!-- /ZINC_BIBLIOGRAPHY -->"}]
        })];
        let library = NoteLibrary::new(&items);
        let runtime = CiteRuntime::new();
        let note = "[x](#zn-cite:442695:v1:odd)\n\n{{BIBLIOGRAPHY}}\n";
        for style in ["apa", "ieee", "chicago-note-bibliography"] {
            let first = runtime.refresh_note(note, &library, style).unwrap();
            let text = first.text.expect("the list is filled");
            assert_eq!(text.matches("<!--").count(), 2, "{text}");
            let second = runtime.refresh_note(&text, &library, style).unwrap();
            assert_eq!((second.text, second.problems), (None, Vec::new()), "{text}");
        }
    }

    #[test]
    fn large_odd_notes_are_read_in_linear_time() {
        let link = "[x](#zn-cite:442695:v1:smith2020)\n\n";
        for part in [
            "| $5 | $6 |\n", "<pre ", "<pre>", "<!--", "<!-- a ", "[", "[[", "[@a", "]", "%%a", "$$a", "$a ",
            "`a``b```", "> ", "- ", "```\n", "[@a]", "![", "[a](", "[a](<", "*a_", "\\[", "[^a]: ", "<a ",
            "{{BIBLIOGRAPHY}}", "<!-- ZINC_BIBLIOGRAPHY -->\n\n", "&lt;",
        ] {
            let note = format!("{link}{}", part.repeat(1024 * 1024 / part.len()));
            let started = std::time::Instant::now();
            scan_note(&note);
            let took = started.elapsed();
            assert!(took.as_millis() < 1_500, "{part:?} took {took:?}");
        }
    }

    /// A small random number generator with a seed, so that a failure can be repeated.
    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % limit as u64) as usize
        }
    }

    const OLD: &str = "[old text](#zn-cite:548101:v1:smith2020)";
    const PLACE: &str = "{{BIBLIOGRAPHY}}";

    /// Read `new` along `old`: only the texts of `OLD` links and whole `PLACE` lines may differ.
    /// Returns how many links and lists are new.
    fn compare(old: &str, new: &str) -> Option<(usize, usize)> {
        let (mut old, mut new) = (old, new);
        let (mut links, mut lists) = (0, 0);
        loop {
            let next = [old.find(OLD), old.find(PLACE)].into_iter().flatten().min();
            let Some(at) = next else {
                return (old == new).then_some((links, lists));
            };
            new = new.strip_prefix(&old[..at])?;
            old = &old[at..];
            if let Some(rest) = old.strip_prefix(OLD) {
                old = rest;
                new = match new.strip_prefix("[(Smith, 2020)](#zn-cite:427161:v1:smith2020)") {
                    Some(rest) => {
                        links += 1;
                        rest
                    }
                    None => new.strip_prefix(OLD)?,
                };
            } else {
                old = &old[PLACE.len()..];
                new = match new.strip_prefix("<!-- ZINC_BIBLIOGRAPHY -->") {
                    Some(rest) => {
                        lists += 1;
                        let (list, rest) = rest.split_once("<!-- /ZINC_BIBLIOGRAPHY ")?;
                        assert!(list.contains("(202"), "an empty list");
                        rest[8..].strip_prefix(" -->")?
                    }
                    None => new.strip_prefix(PLACE)?,
                };
            }
        }
    }

    #[test]
    fn random_mixes_of_syntax_change_only_in_citations_and_the_list() {
        let pieces = [
            OLD, OLD, OLD, PLACE, "\n\n{{BIBLIOGRAPHY}}\n\n", "\n> {{BIBLIOGRAPHY}}\n", "[@jones2021]\n", "\n", "\n", "\n\n", "\n\n", "\r\n", " ", "    ", "\t", "text", "é漢", "[@jones2021]",
            "[@typo]", "[", "]", "(", ")", "](", "[[", "]]", "![[", "![", "`", "``", "```", "\n```\n", "\n~~~\n", "~~~~", "$", "$$",
            "%%", "\\", "<!--", "-->", "<pre>", "</pre>", "<code>", "</code>", "<div>", "\n<b title=\"", "\">", "> ", "\n> ", "\n- ",
            "\n1. ", "\n   ", "\n# ", "\n---\n", "---\n", "|", "\n| a | b |\n|---|---|\n| ", "*", "_", "**", "&lt;", "#zn-cite:v1:smith2020",
            "[a](b)", "\n[ref]: ", "[^1]", "\n[^1]: ", " ^id", "\n> [!note] ", "\n<!-- ZINC_BIBLIOGRAPHY -->\n", "<!-- /ZINC_BIBLIOGRAPHY 00000000 -->",
        ];
        let items = library();
        let library = NoteLibrary::new(&items);
        let runtime = CiteRuntime::new();
        let (mut links, mut lists) = (0, 0);
        for seed in 1..=4_000_u64 {
            let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut note = String::new();
            for _ in 0..2 + random.below(24) {
                note.push_str(pieces[random.below(pieces.len())]);
            }
            let result = runtime.refresh_note(&note, &library, "apa").unwrap();
            assert!(!result.problems.contains(&NoteProblem::Unsafe) || result.text.is_none());
            let Some(text) = result.text else { continue };
            // The list markers among the pieces are themselves a list Zinc may fill.
            if note.contains("ZINC_BIBLIOGRAPHY") {
                let again = runtime.refresh_note(&text, &library, "apa").unwrap();
                assert_eq!(again.text, None, "seed {seed}: {note:?}\n{text:?}");
                continue;
            }
            let Some((new_links, new_lists)) = compare(&note, &text) else {
                panic!("seed {seed}: {note:?}\n{text:?}");
            };
            links += new_links;
            lists += new_lists;
            let again = runtime.refresh_note(&text, &library, "apa").unwrap();
            assert_eq!(again.text, None, "seed {seed}: {note:?}\n{text:?}");
        }
        assert!(links > 500 && lists > 200, "{links} links, {lists} lists");
    }

    #[test]
    fn an_edit_outside_a_citation_or_list_is_refused() {
        let note = "Before [old](#zn-cite:751766:v1:smith2020) after.\n\n{{BIBLIOGRAPHY}}\n\nEnd.\n";
        // An edit of a link takes the text and the address up to its checksum.
        let link = |text: &str| {
            let sum = link_checksum(&ShownText::of(text).look);
            [(Target::Link(0), format!("{text}](#zn-cite:{sum:06}:"))]
        };
        let good = scan_note(note);
        assert!(apply_edits(note, &good, &link("new")).is_some());
        for text in ["a](x) [b", "new\n\npar", "[[", "%%"] {
            assert_eq!(apply_edits(note, &good, &link(text)), None, "{text}");
        }
        for (start, end) in [(6, 11), (7, 11), (9, 11), (0, 11)] {
            let mut bad = scan_note(note);
            bad.citations[0].link.as_mut().unwrap().text = start..end;
            assert_eq!(apply_edits(note, &bad, &link("new")), None, "{start}..{end}");
        }
        let list = format!("<!-- {LIST_START} -->\n\nA\n\n<!-- {LIST_END} 00000000 -->");
        assert_eq!(apply_edits(note, &good, &[(Target::List(0), list)]), None);
    }

    #[test]
    fn a_note_with_the_most_citations_is_quick_enough() {
        let note = format!("{OLD}\n").repeat(MAX_CITATIONS);
        let started = std::time::Instant::now();
        assert!(refresh_in(&note, "apa").text.is_some());
        println!("{MAX_CITATIONS} citations: {:?}", started.elapsed());
        assert!(started.elapsed().as_secs() < 5);
        let note = format!("{note}{OLD}");
        assert_eq!(refresh_in(&note, "apa").problems, [NoteProblem::TooMuch]);
    }

    #[test]
    fn hundreds_of_pasted_citations_are_all_renumbered_at_once() {
        let items: Vec<Value> = (0..260)
            .map(|n| json!({"key": format!("K{n}"), "citationKey": format!("k{n}"), "itemType": "book", "title": "B"}))
            .collect();
        let library = NoteLibrary::new(&items);
        let runtime = CiteRuntime::new();
        let note: String = (0..260).map(|n| format!("[\\[1\\]](#zn-cite:v1:k{n})\n")).collect();
        let result = runtime.refresh_note(&note, &library, "ieee").unwrap();
        let text = result.text.expect("the note changes");
        for (n, line) in text.lines().enumerate() {
            assert!(line.starts_with(&format!("[\\[{}\\]](#zn-cite:", n + 1)), "{line}");
        }
        assert_eq!(result.problems, []);
        assert_eq!(runtime.refresh_note(&text, &library, "ieee").unwrap().text, None);
    }

    #[test]
    fn a_long_refresh_stops_within_a_second_and_leaves_no_half_done_note() {
        // Pasted in another style, each with a page of its own: every one is formatted alone.
        let note: String = (0..MAX_CITATIONS)
            .map(|n| format!("[x](#zn-cite:v1:smith2020%7Cloc={n})\n"))
            .collect();
        let note = note.replacen("[x]", "[(Smith, 2020, p. 0)]", 1);
        let items = library();
        let stop = AtomicBool::new(false);
        let library = NoteLibrary::new(&items).until(&stop);
        let runtime = CiteRuntime::new();
        std::thread::scope(|scope| {
            let refresh = scope.spawn(|| runtime.refresh_note(&note, &library, "apa").unwrap());
            std::thread::sleep(std::time::Duration::from_millis(900));
            assert!(!refresh.is_finished(), "too quick to test");
            stop.store(true, Ordering::Relaxed);
            let stopped = std::time::Instant::now();
            assert_eq!(refresh.join().unwrap().text, None);
            assert!(stopped.elapsed().as_millis() < 1_000, "{:?}", stopped.elapsed());
        });
    }

    #[test]
    fn a_citation_whose_raised_letters_the_editor_dropped_is_taken_over() {
        let text = settled("[1](#zn-cite:v1:smith2020)\n", "nature");
        assert!(text.starts_with("[<sup>1</sup>](#zn-cite:"), "{text}");
        assert_eq!(refresh_in("[**1** x](#zn-cite:v1:smith2020)\n", "nature").text, None);
    }

    #[test]
    fn a_table_row_that_may_be_code_is_left_alone() {
        let link = "[(Smith, 2020)](#zn-cite:v1:smith2020)";
        for (before, line) in [
            ("| a |\n|---|\n| b |\n    ", 4),
            ("| a |\n|---|\n\t", 3),
            ("> | a |\n> |---|\n>     ", 3),
            ("- | a |\n  |---|\n      ", 3),
        ] {
            let result = refresh_in(&format!("{before}| {link} |\n"), "apa");
            assert_eq!(result.text, None, "{before}");
            assert_eq!(result.problems, [NoteProblem::IndentedRow { line }], "{before}");
        }
        for before in ["| a |\n|---|\n   ", "- | a |\n  |---|\n  ", "  - | a |\n    |---|\n    "] {
            assert!(refresh_in(&format!("{before}| {link} |\n"), "apa").text.is_some(), "{before}");
        }
    }

    /// Well-formed blocks: every citation in prose is refreshed, and none in code or the like.
    #[test]
    fn random_well_formed_notes_are_refreshed_completely() {
        let protected = [
            "```md\n{}\n\n{}\n```", "~~~\n```\n{}\n~~~", "    {}\n\n    {}", "> ```\n> {}\n> ```", "1. ```\n   {}\n\n   {}\n   ```",
            "- a\n\n  ~~~\n  {}\n  ~~~", "$$\n{}\n$$", "%%\n{}\n\n{}\n%%", "<!-- {} -->", "<pre>\n{}\n\n{}\n</pre>", "text `{}` text",
            "text [[a {}]] ![[b]]", "text %% {} %% text", "text <code>{}</code>", "$a_{ {} }$",
        ];
        let prose = ["Text {} text {}.", "- a {}\n- b {}", "> [!note] T\n> {}", "| a |\n|---|\n| {} |", "# H {}", "1. a\n\n   {}", "*a* {} **b**"];
        let items = library();
        let library = NoteLibrary::new(&items);
        let runtime = CiteRuntime::new();
        for seed in 1..=1_500_u64 {
            let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let (mut note, mut expected) = (String::new(), String::new());
            for _ in 0..1 + random.below(8) {
                // A paragraph between blocks, so that none continues the one before.
                for text in [&mut note, &mut expected] {
                    text.push_str("Between.\n\n");
                }
                let is_code = random.below(2) == 0;
                let from: &[&str] = if is_code { &protected } else { &prose };
                let block = from[random.below(from.len())];
                note.push_str(&block.replace("{}", OLD));
                let link = if is_code { OLD } else { "[(Smith, 2020)](#zn-cite:427161:v1:smith2020)" };
                expected.push_str(&block.replace("{}", link));
                for text in [&mut note, &mut expected] {
                    text.push_str("\n\n");
                }
            }
            let result = runtime.refresh_note(&note, &library, "apa").unwrap();
            let text = result.text.unwrap_or(note);
            assert_eq!(text, expected, "seed {seed}");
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
            let note = format!("{before}[x](#zn-cite:442695:v1:smith2020){after}");
            assert_eq!(
                settled(&note, "apa"),
                format!("{before}[(Smith, 2020)](#zn-cite:427161:v1:smith2020){after}")
            );
        }
        // Obsidian escapes the `|` of an address inside a table.
        let table = "| [x](#zn-cite:442695:v1:smith2020\\|id=SMITH20A\\|loc=3) |\n";
        assert!(settled(table, "apa").contains("[(Smith, 2020, p. 3)](#zn-cite:112872:v1:smith2020\\|id="));
    }

    #[test]
    fn an_address_with_encoded_separators_is_read_and_kept_as_it_is() {
        // What pasting Zinc's rich citation into Obsidian gives, in and outside a table.
        let address = "v1:smith2020%7Cid=SMITH20A%7Cloc=12;jones2021%7Cid=JONES21A";
        for (before, after) in [("", "\n"), ("| a |\n|---|\n| ", " |\n")] {
            assert_eq!(
                settled(&format!("{before}[\\[7\\]](#zn-cite:375070:{address}){after}"), "ieee"),
                format!("{before}[\\[1, p. 12\\], \\[2\\]](#zn-cite:724621:{address}){after}")
            );
        }
        let current = format!("[\\[1, p. 12\\], \\[2\\]](#zn-cite:724621:{address})\n");
        assert_eq!(refresh_in(&current, "ieee").text, None);
    }

    #[test]
    fn unknown_keys_are_reported_and_their_text_is_kept() {
        let note = "[Old text](#zn-cite:554661:v1:smith2020;gone1999)\n[@smith2020; @typo]\n\n{{BIBLIOGRAPHY}}\n";
        let result = refresh_in(note, "apa");
        assert_eq!(
            result.problems,
            [
                NoteProblem::UnknownKey { line: 1, key: "gone1999".into() },
                NoteProblem::UnknownKey { line: 2, key: "typo".into() },
            ]
        );
        let text = result.text.expect("the known source is listed");
        assert!(text.starts_with("[Old text](#zn-cite:554661:v1:smith2020;gone1999)\n[@smith2020; @typo]\n"));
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
        let link = "[x](#zn-cite:442695:v1:smith2020)\n";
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
