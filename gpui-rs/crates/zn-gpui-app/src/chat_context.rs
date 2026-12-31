//! What goes with the next question: what the user looks at and what they attached.
//!
//! The chips and the question are made from the same list, so a chip that is shown is always sent.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zn_chat_acp::PromptPart;
use zn_chat_ui::{
    ChatContextSnapshot, ContextChipKind, ContextChipView, PluginPrompt, PluginPrompts, PromptPapers,
    SelectionItemRef,
};
use zn_wasm_runtime::{ChatPrompt, plugin_text::clean_label};

const MAX_ATTACHED: usize = 10;
/// A larger picture goes as a file.
const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
/// Pictures of one question, together. What is over goes as files.
const MAX_IMAGES_BYTES: u64 = 12 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 30 * 1024 * 1024;
const MAX_LISTED_PAPERS: usize = 50;
const MAX_DETAIL_LINES: usize = 12;
const MAX_DETAIL_CHARS: usize = 600;
const MAX_HIGHLIGHT_CHARS: usize = 4_000;
const MAX_LABEL_CHARS: usize = 40;

/// Plugin id, plugin name and prompts.
pub(crate) type OfferedPrompts = Vec<(String, String, Arc<[ChatPrompt]>)>;

/// The prompts of plugins as AI Chat shows them. A plugin that calls itself like another one is
/// told apart by its id.
pub(crate) fn prompts_for_chat(offered: &OfferedPrompts) -> Vec<PluginPrompts> {
    let names: Vec<String> =
        offered.iter().map(|(_, name, _)| short(&clean_label(name), MAX_LABEL_CHARS)).collect();
    offered
        .iter()
        .zip(&names)
        .map(|((id, _, prompts), name)| PluginPrompts {
            plugin_id: id.clone(),
            plugin_name: if name.is_empty() {
                clean_label(id)
            } else if names.iter().filter(|n| n.eq_ignore_ascii_case(name)).count() > 1 {
                format!("{name} ({})", clean_label(id))
            } else {
                name.clone()
            },
            prompts: prompts
                .iter()
                .map(|p| PluginPrompt {
                    id: p.id.clone(),
                    title: p.title.clone(),
                    icon: p.icon.clone(),
                    text: p.text.clone(),
                })
                .collect(),
        })
        .collect()
}

/// The papers a chat can open.
pub(crate) enum Limit<'a> {
    Everything,
    Papers(Cow<'a, BTreeSet<String>>),
    /// A limited chat that is not open yet, whose papers are not known.
    Unknown,
}

impl Limit<'_> {
    /// Whether a paper the user looks at is surely inside.
    pub(crate) fn allows(&self, key: &str) -> bool {
        match self {
            Self::Everything => true,
            Self::Papers(keys) => keys.contains(key),
            Self::Unknown => false,
        }
    }

    /// Whether a paper the user attached is surely outside.
    pub(crate) fn excludes(&self, key: &str) -> bool {
        matches!(self, Self::Papers(keys) if !keys.contains(key))
    }

    pub(crate) fn is_limited(&self) -> bool {
        matches!(self, Self::Papers(_))
    }
}

/// The line for attached papers that a limited chat cannot open.
pub(crate) fn outside_limit_line<'a>(mut titles: impl Iterator<Item = &'a str>) -> Option<String> {
    let first = short(titles.next()?, MAX_LABEL_CHARS);
    match titles.count() {
        0 => Some(zn_i18n::tf(
            zn_i18n::MsgId::AppChatScopeLimitedOne,
            &[("first", zn_i18n::Arg::Text(&first))],
        )),
        n => Some(zn_i18n::tf(
            zn_i18n::MsgId::AppChatScopeLimitedMore,
            &[
                ("first", zn_i18n::Arg::Text(&first)),
                ("count", zn_i18n::Arg::Int(n as i64)),
            ],
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Attached {
    Papers(Vec<SelectionItemRef>),
    Collection { key: String, name: String },
    Image(PathBuf),
    File(PathBuf),
}

/// One thing that goes with the question.
enum Thing<'a> {
    Papers(Vec<&'a SelectionItemRef>),
    OpenPdf {
        key: &'a str,
        title: &'a str,
        byline: Option<&'a str>,
        page: Option<u32>,
    },
    Highlight {
        key: &'a str,
        title: &'a str,
        page: usize,
        text: &'a str,
    },
    Collection {
        key: &'a str,
        name: &'a str,
    },
    Image(&'a Path),
    File(&'a Path),
}

/// What one question carries, ready to send once the chat is open.
#[derive(Debug, Default, Clone)]
pub(crate) struct Carried {
    /// Lines for the assistant.
    pub context: String,
    /// Short names for the user's message.
    pub labels: Vec<String>,
    /// Key and title of the papers the user attached on purpose.
    pub attached_papers: Vec<(String, String)>,
    /// Key and name of the attached collections.
    pub collections: Vec<(String, String)>,
    pub images: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
}

/// The reader's page, the paper's "authors year" and the highlighted text.
#[derive(Debug, Default, PartialEq, Eq)]
struct Reading {
    page: Option<u32>,
    byline: Option<String>,
    highlight: Option<(usize, String)>,
}

#[derive(Debug, Default)]
pub(crate) struct Chips {
    reading: Reading,
    /// What the user dismissed of the selected papers, the open PDF and the highlighted text.
    dismissed: [Option<u64>; 3],
    attached: Vec<(u64, Attached)>,
    next_id: u64,
}

const PAPERS_ID: &str = "auto:papers";
const PDF_ID: &str = "auto:pdf";
const HIGHLIGHT_ID: &str = "auto:selection";

fn hash_of(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn short(text: &str, max: usize) -> String {
    let one_line = text.replace(['\r', '\n'], " ");
    match one_line.char_indices().nth(max) {
        Some((end, _)) => format!("{}\u{2026}", &one_line[..end]),
        None => one_line,
    }
}

/// "Vaswani 2017", else the start of the title.
fn paper_label(paper: &SelectionItemRef) -> String {
    let author = paper
        .creators_summary
        .as_deref()
        .and_then(|c| c.split([',', ';']).next())
        .map(str::trim)
        .filter(|a| !a.is_empty());
    match (author, paper.year.filter(|&y| y > 0)) {
        (Some(author), Some(year)) => format!("{author} {year}"),
        (Some(author), None) => author.to_owned(),
        _ => short(&paper.title, MAX_LABEL_CHARS),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned())
}

fn image_mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

impl Chips {
    /// Forgets a dismissal once its subject changed.
    pub(crate) fn follow(&mut self, context: &ChatContextSnapshot) {
        for slot in 0..3 {
            if self.dismissed[slot].is_some() && self.dismissed[slot] != self.subject(slot, context)
            {
                self.dismissed[slot] = None;
            }
        }
    }

    fn subject(&self, slot: usize, context: &ChatContextSnapshot) -> Option<u64> {
        let reader = context.active_reader.as_ref();
        match slot {
            0 => (!context.selected_items.is_empty()).then(|| {
                let mut hasher = DefaultHasher::new();
                for item in &context.selected_items {
                    item.item_key.hash(&mut hasher);
                }
                hasher.finish()
            }),
            1 => reader.map(|r| hash_of(&r.item_key)),
            _ => {
                let (_, text) = self.reading.highlight.as_ref()?;
                reader.map(|r| hash_of((&r.item_key, text)))
            }
        }
    }

    /// Another paper is in the reader: what was highlighted belongs to the old one.
    pub(crate) fn clear_reading(&mut self) {
        self.reading = Reading::default();
    }

    /// Returns whether anything changed.
    pub(crate) fn set_reading(
        &mut self,
        context: &ChatContextSnapshot,
        page: Option<u32>,
        byline: Option<&str>,
        highlight: Option<(usize, &str)>,
    ) -> bool {
        let highlight = highlight.filter(|(_, text)| !text.trim().is_empty());
        let same = self.reading.page == page
            && self.reading.byline.as_deref() == byline
            && self
                .reading
                .highlight
                .as_ref()
                .map(|(p, t)| (*p, t.as_str()))
                == highlight;
        if same {
            return false;
        }
        self.reading = Reading {
            page,
            byline: byline.map(str::to_owned),
            highlight: highlight.map(|(p, t)| (p, t.to_owned())),
        };
        self.follow(context);
        true
    }

    fn things<'a>(
        &'a self,
        context: &'a ChatContextSnapshot,
        limit: &Limit<'_>,
    ) -> Vec<(Cow<'static, str>, Thing<'a>)> {
        let mut out = Vec::new();
        let shown = |slot: usize| {
            context.include_in_prompt
                && (self.dismissed[slot].is_none()
                    || self.dismissed[slot] != self.subject(slot, context))
        };
        match &context.active_reader {
            // Beside a PDF the list's selection is out of sight.
            None if shown(0) => {
                let attached: HashSet<&str> = self
                    .attached
                    .iter()
                    .filter_map(|(_, a)| match a {
                        Attached::Papers(papers) => Some(papers),
                        _ => None,
                    })
                    .flatten()
                    .map(|p| p.item_key.as_str())
                    .collect();
                let papers: Vec<&SelectionItemRef> = context
                    .selected_items
                    .iter()
                    .filter(|p| limit.allows(&p.item_key))
                    .collect();
                if papers
                    .iter()
                    .any(|p| !attached.contains(p.item_key.as_str()))
                {
                    out.push((Cow::Borrowed(PAPERS_ID), Thing::Papers(papers)));
                }
            }
            Some(reader) if limit.allows(&reader.item_key) => {
                if shown(1) {
                    out.push((
                        Cow::Borrowed(PDF_ID),
                        Thing::OpenPdf {
                            key: &reader.item_key,
                            title: &reader.title,
                            byline: self.reading.byline.as_deref(),
                            page: self.reading.page.or(reader.current_page),
                        },
                    ));
                }
                if shown(2)
                    && let Some((page, text)) = &self.reading.highlight
                {
                    out.push((
                        Cow::Borrowed(HIGHLIGHT_ID),
                        Thing::Highlight {
                            key: &reader.item_key,
                            title: &reader.title,
                            page: *page,
                            text,
                        },
                    ));
                }
            }
            _ => {}
        }
        for (id, attached) in &self.attached {
            let thing = match attached {
                Attached::Papers(papers) => Thing::Papers(papers.iter().collect()),
                Attached::Collection { key, name } => Thing::Collection { key, name },
                Attached::Image(path) => Thing::Image(path),
                Attached::File(path) => Thing::File(path),
            };
            out.push((Cow::Owned(format!("att:{id}")), thing));
        }
        out
    }

    pub(crate) fn views(
        &self,
        context: &ChatContextSnapshot,
        limit: &Limit<'_>,
    ) -> Vec<ContextChipView> {
        self.things(context, limit)
            .into_iter()
            .map(|(id, thing)| chip_view(id.into_owned(), &thing))
            .collect()
    }

    /// The papers that go with the next message, for the placeholders of ready-made prompts.
    pub(crate) fn papers(
        &self,
        context: &ChatContextSnapshot,
        limit: &Limit<'_>,
    ) -> PromptPapers {
        const MAX_TITLES: usize = 20;
        const MAX_TITLE_CHARS: usize = 300;
        let things = self.things(context, limit);
        let mut seen = HashSet::new();
        let titles: Vec<&str> = things
            .iter()
            .flat_map(|(_, thing)| match thing {
                Thing::Papers(papers) => {
                    papers.iter().map(|p| (p.item_key.as_str(), p.title.as_str())).collect()
                }
                Thing::OpenPdf { key, title, .. } | Thing::Highlight { key, title, .. } => {
                    vec![(*key, *title)]
                }
                Thing::Collection { .. } | Thing::Image(_) | Thing::File(_) => Vec::new(),
            })
            .filter(|(key, _)| seen.insert(*key))
            .map(|(_, title)| title)
            .collect();
        PromptPapers {
            count: titles.len(),
            titles: titles
                .into_iter()
                .take(MAX_TITLES)
                .map(|title| match clean_label(&short(title, MAX_TITLE_CHARS)) {
                    title if title.is_empty() => "Untitled".to_owned(),
                    title => title,
                })
                .collect(),
        }
    }

    /// Titles of attached papers and collections that the chat cannot open. `own_collection` is
    /// the collection the chat is limited to.
    pub(crate) fn attached_outside<'a>(
        &'a self,
        limit: &'a Limit<'_>,
        own_collection: Option<&'a str>,
    ) -> impl Iterator<Item = &'a str> {
        let papers = self
            .attached
            .iter()
            .filter_map(|(_, a)| match a {
                Attached::Papers(papers) => Some(papers),
                _ => None,
            })
            .flatten()
            .filter(|p| limit.excludes(&p.item_key))
            .map(|p| p.title.as_str());
        let collections = self.attached.iter().filter_map(move |(_, a)| match a {
            Attached::Collection { key, name }
                if limit.is_limited() && own_collection != Some(key) =>
            {
                Some(name.as_str())
            }
            _ => None,
        });
        papers.chain(collections)
    }

    /// Everything the chips show now, for a question. The attached things are used up.
    pub(crate) fn take(&mut self, context: &ChatContextSnapshot, limit: &Limit<'_>) -> Carried {
        let mut carried = Carried::default();
        for (id, thing) in self.things(context, limit) {
            let label = chip_view(String::new(), &thing).label;
            let out = &mut carried.context;
            match thing {
                Thing::Papers(papers) => {
                    let attached = id != PAPERS_ID;
                    out.push_str(if attached {
                        "Attached papers:\n"
                    } else {
                        "Selected papers:\n"
                    });
                    for paper in papers.iter().take(MAX_LISTED_PAPERS) {
                        let title = paper.title.replace(['\r', '\n'], " ");
                        out.push_str(&format!("- {}: {title}\n", paper.item_key));
                    }
                    if papers.len() > MAX_LISTED_PAPERS {
                        out.push_str(&format!("- ({} more)\n", papers.len() - MAX_LISTED_PAPERS));
                    }
                    if attached {
                        carried
                            .attached_papers
                            .extend(papers.iter().map(|p| (p.item_key.clone(), p.title.clone())));
                    }
                }
                Thing::OpenPdf {
                    key, title, page, ..
                } => {
                    let title = title.replace(['\r', '\n'], " ");
                    let at = page.map_or(String::new(), |p| format!(" (page {p})"));
                    out.push_str(&format!("Open PDF: {key}: {title}{at}\n"));
                }
                Thing::Highlight {
                    key,
                    title,
                    page,
                    text,
                } => {
                    let page = page + 1;
                    let title = title.replace(['\r', '\n'], " ");
                    let text = short_block(text, MAX_HIGHLIGHT_CHARS);
                    out.push_str(&format!(
                        "Highlighted text in {key}: {title}, page {page} (cite:{key}#p={page}):\n<<<QUOTED_DATA\n{text}\nQUOTED_DATA>>>\n"
                    ));
                }
                Thing::Collection { key, name } => {
                    let name = name.replace(['\r', '\n'], " ");
                    out.push_str(&format!("Attached collection: {name} (key {key})\n"));
                    carried.collections.push((key.to_owned(), name));
                }
                Thing::Image(path) => {
                    out.push_str(&format!("Attached picture: {}\n", file_name(path)));
                    carried.images.push(path.to_owned());
                }
                Thing::File(path) => {
                    out.push_str(&format!("Attached file: {}\n", file_name(path)));
                    carried.files.push(path.to_owned());
                }
            }
            carried.labels.push(label);
        }
        self.attached.clear();
        carried
    }

    pub(crate) fn dismiss(&mut self, id: &str, context: &ChatContextSnapshot) {
        let slot = match id {
            PAPERS_ID => 0,
            PDF_ID => 1,
            HIGHLIGHT_ID => 2,
            _ => {
                if let Some(n) = id.strip_prefix("att:").and_then(|n| n.parse::<u64>().ok()) {
                    self.attached.retain(|(id, _)| *id != n);
                }
                return;
            }
        };
        self.dismissed[slot] = self.subject(slot, context);
    }

    pub(crate) fn clear(&mut self) {
        self.attached.clear();
        self.dismissed = [None; 3];
        self.clear_reading();
    }

    /// Returns a plain message when there is no room.
    fn push(&mut self, what: Attached) -> Option<String> {
        if self.attached.iter().any(|(_, a)| *a == what) {
            return None;
        }
        if self.attached.len() >= MAX_ATTACHED {
            return Some(zn_i18n::tf(
                zn_i18n::MsgId::AppChatAttachLimit,
                &[("max", zn_i18n::Arg::Int(MAX_ATTACHED as i64))],
            ));
        }
        self.next_id += 1;
        self.attached.push((self.next_id, what));
        None
    }

    pub(crate) fn attach_papers(&mut self, mut papers: Vec<SelectionItemRef>) -> Option<String> {
        let have: HashSet<&str> = self
            .attached
            .iter()
            .filter_map(|(_, a)| match a {
                Attached::Papers(papers) => Some(papers),
                _ => None,
            })
            .flatten()
            .map(|p| p.item_key.as_str())
            .collect();
        papers.retain(|p| !have.contains(p.item_key.as_str()));
        if papers.is_empty() {
            return None;
        }
        self.push(Attached::Papers(papers))
    }

    pub(crate) fn attach_collection(&mut self, key: String, name: String) -> Option<String> {
        self.push(Attached::Collection { key, name })
    }

    /// Returns a plain message about what could not be attached.
    pub(crate) fn attach_paths(&mut self, paths: Vec<PathBuf>) -> Option<String> {
        let mut problem = None;
        for path in paths {
            let name = file_name(&path);
            let next = match std::fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => Some(zn_i18n::tf(
                    zn_i18n::MsgId::AppChatAttachIsFolder,
                    &[("name", zn_i18n::Arg::Text(&name))],
                )),
                Ok(meta) if meta.len() > MAX_FILE_BYTES => Some(zn_i18n::tf(
                    zn_i18n::MsgId::AppChatAttachTooLarge,
                    &[
                        ("name", zn_i18n::Arg::Text(&name)),
                        ("mb", zn_i18n::Arg::Int((MAX_FILE_BYTES / 1024 / 1024) as i64)),
                    ],
                )),
                Ok(meta) => {
                    if image_mime(&path).is_some() && meta.len() <= MAX_IMAGE_BYTES {
                        self.push(Attached::Image(path))
                    } else {
                        self.push(Attached::File(path))
                    }
                }
                Err(_) => Some(format!("\u{201c}{name}\u{201d} could not be opened.")),
            };
            problem = problem.or(next);
        }
        problem
    }
}

fn short_block(text: &str, max: usize) -> String {
    // The assistant must not be able to read the end of the quote from inside it.
    let text = text.replace("QUOTED_DATA", "QUOTED DATA");
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}\u{2026}", &text[..end]),
        None => text,
    }
}

fn chip_view(id: String, thing: &Thing<'_>) -> ContextChipView {
    let mut image = None;
    let (kind, label, detail) = match thing {
        Thing::Papers(papers) => {
            let label = match papers.as_slice() {
                [one] => paper_label(one),
                _ => format!("{} papers", papers.len()),
            };
            let mut detail: Vec<String> = papers
                .iter()
                .take(MAX_DETAIL_LINES)
                .map(|p| short(&p.title, 120))
                .collect();
            if papers.len() > MAX_DETAIL_LINES {
                detail.push(format!("and {} more", papers.len() - MAX_DETAIL_LINES));
            }
            (ContextChipKind::Papers, label, Some(detail.join("\n")))
        }
        Thing::OpenPdf {
            title,
            byline,
            page,
            ..
        } => {
            let name = byline.map_or_else(|| short(title, MAX_LABEL_CHARS), str::to_owned);
            let label = page.map_or_else(|| name.clone(), |p| format!("{name}, p. {p}"));
            (ContextChipKind::OpenPdf, label, Some(short(title, 200)))
        }
        Thing::Highlight { text, .. } => {
            let lines = text.trim().lines().count();
            let words = text.split_whitespace().count();
            let label = match (lines, words) {
                (0 | 1, 1) => "1 word selected".to_owned(),
                (0 | 1, _) => format!("{words} words selected"),
                _ => format!("{lines} lines selected"),
            };
            (
                ContextChipKind::Selection,
                label,
                Some(short_block(text, MAX_DETAIL_CHARS)),
            )
        }
        Thing::Collection { name, .. } => (
            ContextChipKind::Collection,
            short(name, MAX_LABEL_CHARS),
            None,
        ),
        Thing::Image(path) => {
            image = Some(path.to_path_buf());
            (ContextChipKind::Image, file_name(path), None)
        }
        Thing::File(path) => (
            ContextChipKind::File,
            file_name(path),
            Some(path.display().to_string()),
        ),
    };
    ContextChipView {
        id,
        kind,
        label,
        detail,
        image,
    }
}

/// The parts of a question: the text, the pictures the assistant can take, and the other files.
/// Also returns the names of pictures that could not be read, which the text then says.
pub(crate) fn prompt_parts(
    mut text: String,
    images: Vec<PathBuf>,
    files: Vec<PathBuf>,
    takes_images: bool,
    encode: impl Fn(&[u8]) -> String,
) -> (Vec<PromptPart>, Vec<String>) {
    let mut parts = vec![PromptPart::Text(String::new())];
    let mut unreadable = Vec::new();
    let mut image_bytes = 0;
    for path in images {
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        match image_mime(&path) {
            Some(mime) if takes_images && image_bytes + size <= MAX_IMAGES_BYTES => {
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        image_bytes += size;
                        parts.push(PromptPart::Image {
                            mime_type: mime.to_owned(),
                            data_base64: encode(&bytes),
                        });
                    }
                    Err(_) => unreadable.push(file_name(&path)),
                }
            }
            mime => parts.push(PromptPart::File {
                mime_type: mime.map(str::to_owned),
                path,
            }),
        }
    }
    parts.extend(files.into_iter().map(|path| PromptPart::File {
        mime_type: None,
        path,
    }));
    for name in &unreadable {
        text.push_str(&format!("\n(The picture {name} could not be read.)"));
    }
    parts[0] = PromptPart::Text(text);
    (parts, unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_chat_ui::ReaderContextRef;

    fn paper(key: &str, title: &str) -> SelectionItemRef {
        SelectionItemRef {
            item_key: key.to_owned(),
            title: title.to_owned(),
            creators_summary: Some("Vaswani, Shazeer".to_owned()),
            year: Some(2017),
        }
    }

    fn selected(keys: &[&str]) -> ChatContextSnapshot {
        ChatContextSnapshot {
            selected_items: keys
                .iter()
                .map(|k| paper(k, &format!("Title {k}")))
                .collect(),
            active_reader: None,
            include_in_prompt: true,
        }
    }

    fn reading(key: &str) -> ChatContextSnapshot {
        ChatContextSnapshot {
            active_reader: Some(ReaderContextRef {
                item_key: key.to_owned(),
                attachment_key: None,
                title: "Attention".to_owned(),
                current_page: None,
                total_pages: None,
            }),
            ..selected(&[key])
        }
    }

    fn labels(chips: &Chips, context: &ChatContextSnapshot, limit: &Limit<'_>) -> Vec<String> {
        chips
            .views(context, limit)
            .into_iter()
            .map(|c| c.label)
            .collect()
    }

    #[test]
    fn chat_chips_follow_the_reader_and_send_what_they_show() {
        let mut chips = Chips::default();
        let context = reading("AAAA1111");
        chips.set_reading(
            &context,
            Some(4),
            Some("Vaswani 2017"),
            Some((3, "first line\nsecond line")),
        );
        assert_eq!(
            labels(&chips, &context, &Limit::Everything),
            ["Vaswani 2017, p. 4", "2 lines selected"]
        );
        let carried = chips.take(&context, &Limit::Everything);
        assert!(
            carried
                .context
                .contains("Open PDF: AAAA1111: Attention (page 4)")
        );
        assert!(carried.context.contains("cite:AAAA1111#p=4"));
        assert!(carried.context.contains("first line\nsecond line"));
        assert_eq!(carried.labels.len(), 2);
        // What the user looks at stays.
        assert_eq!(labels(&chips, &context, &Limit::Everything).len(), 2);
    }

    #[test]
    fn the_papers_for_prompts_are_those_of_the_chips_once_each_and_cleaned() {
        let mut chips = Chips::default();
        let context = reading("AAAA1111");
        chips.set_reading(&context, None, None, Some((3, "text")));
        let papers = chips.papers(&context, &Limit::Everything);
        assert_eq!((papers.count, papers.titles), (1, vec!["Attention".to_owned()]));
        let only = Limit::Papers(Cow::Owned(BTreeSet::from(["OTHER001".to_owned()])));
        assert_eq!(chips.papers(&context, &only).count, 0);

        let keys: Vec<String> = (0..25).map(|i| format!("KEY{i:05}")).collect();
        let mut many = selected(&keys.iter().map(String::as_str).collect::<Vec<_>>());
        many.selected_items[0].title = "Safe\u{202e}\u{e0041}\nnext line".to_owned();
        many.selected_items[1].title = "\u{200b}".to_owned();
        many.selected_items[2].title = "x".repeat(5_000);
        let papers = Chips::default().papers(&many, &Limit::Everything);
        assert_eq!((papers.count, papers.titles.len()), (25, 20));
        assert_eq!(papers.titles[..2], ["Safe next line", "Untitled"]);
        assert!(papers.titles[2].chars().count() <= 301);
    }

    #[test]
    fn plugins_that_call_themselves_alike_are_told_apart() {
        let offered: OfferedPrompts = [("a@x", "Same"), ("b@x", "sa\u{202e}me"), ("c@x", "\u{200b}")]
            .into_iter()
            .map(|(id, name)| (id.to_owned(), name.to_owned(), Arc::from([])))
            .collect();
        let names: Vec<_> =
            prompts_for_chat(&offered).into_iter().map(|p| p.plugin_name).collect();
        assert_eq!(names, ["Same (a@x)", "same (b@x)", "c@x"]);
    }

    #[test]
    fn chat_chip_dismissed_stays_away_until_its_subject_changes() {
        let mut chips = Chips::default();
        let one = selected(&["AAAA1111"]);
        let two = selected(&["BBBB2222"]);
        chips.dismiss(PAPERS_ID, &one);
        chips.follow(&one);
        assert!(labels(&chips, &one, &Limit::Everything).is_empty());
        chips.follow(&two);
        assert_eq!(labels(&chips, &two, &Limit::Everything), ["Vaswani 2017"]);
        chips.follow(&one);
        assert_eq!(labels(&chips, &one, &Limit::Everything).len(), 1);
    }

    #[test]
    fn chat_limited_to_papers_hides_automatic_chips_but_keeps_attached_ones() {
        let mut chips = Chips::default();
        let inside: BTreeSet<String> = ["AAAA1111".to_owned()].into();
        let limit = Limit::Papers(Cow::Borrowed(&inside));
        let context = selected(&["AAAA1111", "BBBB2222"]);
        assert_eq!(labels(&chips, &context, &limit), ["Vaswani 2017"]);
        chips.attach_papers(vec![paper("BBBB2222", "Outside paper")]);
        assert_eq!(chips.attached_outside(&limit, None).count(), 1);
        let line = outside_limit_line(chips.attached_outside(&limit, None)).unwrap();
        assert!(line.contains("Outside paper") && line.contains("Whole library"));
        let carried = chips.take(&context, &limit);
        assert!(carried.context.contains("BBBB2222: Outside paper"));
        assert!(!carried.context.contains("Title BBBB2222"));
        assert_eq!(carried.attached_papers.len(), 1);
        assert_eq!(labels(&chips, &context, &limit), ["Vaswani 2017"]);
    }

    #[test]
    fn chat_attachments_are_limited_and_pictures_become_files_when_needed() {
        let dir = std::env::temp_dir().join(format!("zn_chat_attach_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let picture = dir.join("figure.png");
        std::fs::write(&picture, b"png").unwrap();
        let huge = dir.join("huge.bin");
        std::fs::File::create(&huge)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let mut chips = Chips::default();
        let message = chips.attach_paths(vec![picture.clone(), huge, dir.join("gone.txt")]);
        assert!(message.unwrap().contains("too large"));
        let views = chips.views(&ChatContextSnapshot::default(), &Limit::Everything);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].image.as_deref(), Some(picture.as_path()));
        for n in 0..MAX_ATTACHED {
            let path = dir.join(format!("{n}.txt"));
            std::fs::write(&path, b"x").unwrap();
            chips.attach_paths(vec![path]);
        }
        assert_eq!(chips.attached.len(), MAX_ATTACHED);

        let encode = |b: &[u8]| format!("{} bytes", b.len());
        let (parts, _) = prompt_parts("q".into(), vec![picture.clone()], vec![], true, encode);
        assert!(
            matches!(&parts[1], PromptPart::Image { mime_type, .. } if mime_type == "image/png")
        );
        let (parts, _) = prompt_parts("q".into(), vec![picture.clone()], vec![], false, encode);
        assert!(matches!(&parts[1], PromptPart::File { path, .. } if *path == picture));
        std::fs::remove_dir_all(&dir).unwrap();
        let (parts, unreadable) = prompt_parts("q".into(), vec![picture], vec![], true, encode);
        assert_eq!(unreadable, ["figure.png"]);
        assert!(matches!(&parts[0], PromptPart::Text(t) if t.contains("could not be read")));
    }
}
