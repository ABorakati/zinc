//! `zinc://` links to items and files, in the form of Zotero's `zotero://` links:
//!
//! - `zinc://select/library/items/<KEY>` selects an item;
//! - `zinc://open-file/library/items/<KEY>?page=<N>` opens a file, or the main file of an item;
//! - `open-pdf` is Zotero's name for `open-file`, so that its links work with only the scheme changed;
//! - `?annotation=<KEY>` goes to a highlight or another annotation in the file;
//! - `groups/<ID>` in place of `library` names a group library;
//! - `@<citation key>` can stand in place of `<KEY>`, as with Better BibTeX for Zotero;
//! - `library` can be left out: `zinc://select/items/<KEY>`.

use gpui::{ClipboardItem, Context};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::annotations::annotation_owner;
use zn_db::db::libraries::USER_LIBRARY;
use zn_doc_cite::universal_cite::percent_decode_component;
use zn_services::bbt_service::items_for_citekey;

use crate::attachment_kind::{AttachmentKind, classify_attachment};
use crate::types::{ActiveTab, LibraryView, ToastKind};

use super::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkItem {
    /// A key is unique in the whole library file.
    Key(String),
    /// A citation key belongs to one library: a group, or My Library.
    CitationKey { key: String, group: Option<i64> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZincLink {
    pub item: LinkItem,
    /// Open the file, not only select the item.
    pub open: bool,
    /// The page to open, counted from 1.
    pub page: Option<usize>,
    /// The key of the annotation to go to.
    pub annotation: Option<String>,
}

/// Reads a `zinc://` link.
pub fn parse_zinc_link(link: &str) -> Option<ZincLink> {
    let link = link.trim();
    let (scheme, rest) = link.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("zinc") {
        return None;
    }
    let rest = rest.split('#').next()?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    let (action, group, key) = match parts.as_slice() {
        [action, "library", "items", key] => (*action, None, *key),
        [action, "groups", group, "items", key] => (*action, Some(group.parse().ok()?), *key),
        [action, "items", key] => (*action, None, *key),
        _ => return None,
    };
    let open = match action {
        "select" => false,
        // Zotero says `open-pdf` for every kind of file.
        "open-file" | "open-pdf" => true,
        _ => return None,
    };
    let key = percent_decode_component(key);
    let item = match key.strip_prefix('@') {
        Some("") => return None,
        Some(key) => LinkItem::CitationKey {
            key: key.to_owned(),
            group,
        },
        None if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric()) => return None,
        None => LinkItem::Key(key),
    };
    let value = |name: &str| {
        let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
        pairs.find(|(key, _)| open && *key == name).map(|(_, value)| value)
    };
    let page = value("page").and_then(|page| page.parse().ok()).filter(|page| *page > 0);
    let annotation = value("annotation")
        .filter(|key| !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_owned);
    Some(ZincLink {
        item,
        open,
        page,
        annotation,
    })
}

/// The key of the item with this citation key. Of several, a pinned citation key goes first.
fn item_with_citation_key(db: &dyn SqlBackend, key: &str, group: Option<i64>) -> Option<String> {
    let library_id = match group {
        None => USER_LIBRARY,
        Some(group) => db
            .query_rows(
                "SELECT id FROM libraries WHERE type = 'group' AND group_id = ?",
                &[SqlValue::Integer(group)],
            )
            .ok()?
            .first()?
            .get_i64("id")?,
    };
    items_for_citekey(db, key, library_id).ok()?.into_iter().next()
}

/// The item a link points at, and the item in the list it belongs to.
struct LinkTarget {
    root: String,
    library_id: i64,
    /// The file or note the link names, when it is not the item itself.
    child: Option<(String, String)>,
}

fn link_target(db: &dyn SqlBackend, key: &str) -> Option<LinkTarget> {
    let row = |key: &str| {
        let rows = db
            .query_rows(
                "SELECT library_id, parent_key, item_type FROM items WHERE key = ?",
                &[SqlValue::Text(key.to_owned())],
            )
            .ok()?;
        let row = rows.first()?;
        Some((
            row.get_i64("library_id")?,
            row.get_str("parent_key")
                .filter(|parent| !parent.is_empty())
                .map(str::to_owned),
            row.get_str("item_type").unwrap_or_default().to_owned(),
        ))
    };
    let (mut library_id, mut parent, mut item_type) = row(key)?;
    let mut root = key.to_owned();
    let mut child = None;
    // An annotation is below its file, and the file below the paper.
    for _ in 0..3 {
        let Some(above) = parent else { break };
        child = Some((root, item_type));
        (library_id, parent, item_type) = row(&above)?;
        root = above;
    }
    Some(LinkTarget {
        root,
        library_id,
        child,
    })
}

impl AppState {
    /// Follow a `zinc://` link and bring the window to the front.
    pub fn open_zinc_link(&mut self, link: &str, cx: &mut Context<Self>) {
        self.services_rt.pending_reveal_activate = true;
        cx.notify();
        let Some(wanted) = parse_zinc_link(link) else {
            self.toast(
                "Zinc cannot open this link",
                Some(link.chars().take(200).collect()),
                ToastKind::Error,
                cx,
            );
            return;
        };
        let key = match &wanted.item {
            LinkItem::Key(key) => Some(key.clone()),
            LinkItem::CitationKey { key, group } => {
                let found = item_with_citation_key(self.db(), key, *group);
                // The lookup first stores citation keys that are not made yet.
                self.services.acknowledge_db_self_write();
                found
            }
        };
        let Some((key, target)) = key.and_then(|key| Some((key.clone(), link_target(self.db(), &key)?)))
        else {
            self.toast(
                "The item of this link is not in your library",
                Some(link.chars().take(200).collect()),
                ToastKind::Error,
                cx,
            );
            return;
        };
        if target.library_id != self.library_id {
            self.switch_library(target.library_id, LibraryView::MyLibrary, cx);
        }
        let file = target
            .child
            .as_ref()
            .filter(|(_, item_type)| item_type == "attachment")
            .map(|(key, _)| key.clone());
        let open = wanted.open.then(|| match &file {
            Some(file) => file.clone(),
            None if target.root == key && self.is_attachment(&target.root) => {
                target.root.clone()
            }
            // The annotation knows its file; otherwise the main file opens.
            None => wanted
                .annotation
                .as_deref()
                .and_then(|annotation| annotation_owner(self.db(), annotation).ok().flatten())
                .filter(|file| {
                    link_target(self.db(), file).is_some_and(|place| place.root == target.root)
                })
                .unwrap_or_else(|| "primary".to_owned()),
        });
        if let Some(page) = wanted.page {
            let tab = open.clone().filter(|key| key != "primary");
            self.pending_reader_jump =
                Some((tab.unwrap_or_else(|| target.root.clone()), page - 1, None));
        }
        self.extra.pending_reader_annotation =
            open.clone().filter(|key| key != "primary").zip(wanted.annotation.clone());
        if self.reveal_item_when_loaded(&target.root, open, cx) && wanted.open {
            self.keep_place_for_the_open_pdf(wanted.annotation);
        }
        // A link to a file or a note of a paper shows it in the item pane.
        if !wanted.open
            && self.right_open
            && let Some((child, item_type)) = target.child
        {
            let section = if item_type == "note" { "notes" } else { "attachments" };
            self.set_itempane_section_collapsed(section, false);
            self.pending_section_jump = Some((target.root, section.into()));
            if item_type == "note" {
                self.editing_note_key = Some(child);
            } else {
                self.pending_attachment_jump = Some(child);
            }
        }
    }

    /// Only the PDF reader goes to a page or an annotation. The place in a link must not wait for
    /// another file of the paper.
    fn keep_place_for_the_open_pdf(&mut self, annotation: Option<String>) {
        let pdf = match &self.active_tab {
            ActiveTab::Reader(id) => self.reader_tabs.iter().find(|tab| tab.id == *id),
            _ => None,
        }
        .filter(|tab| {
            classify_attachment(&tab.content_type, tab.file_path.as_deref()) == AttachmentKind::Pdf
        })
        .map(|tab| tab.id.clone());
        self.pending_reader_jump = pdf
            .clone()
            .zip(self.pending_reader_jump.take())
            .map(|(file, (_, page, quote))| (file, page, quote));
        self.extra.pending_reader_annotation = pdf.zip(annotation);
    }

    fn is_attachment(&self, key: &str) -> bool {
        self.db()
            .query_rows(
                "SELECT 1 AS found FROM items WHERE key = ? AND item_type = 'attachment'",
                &[SqlValue::Text(key.to_owned())],
            )
            .is_ok_and(|rows| !rows.is_empty())
    }

    /// The link that selects an item in Zinc, or opens a file of a paper. The link of a file stays
    /// with this file when the paper gets another main file.
    pub fn zinc_link(&self, key: &str) -> String {
        let action = if self.is_file_of_a_paper(key) { "open-file" } else { "select" };
        format!("zinc://{action}/{}/items/{key}", self.link_library(key))
    }

    fn is_file_of_a_paper(&self, key: &str) -> bool {
        self.db()
            .query_rows(
                "SELECT 1 AS found FROM items i JOIN attachments a ON a.item_key = i.key
                 WHERE i.key = ? AND COALESCE(i.parent_key, '') <> '' AND a.link_mode <> 'linked_url'",
                &[SqlValue::Text(key.to_owned())],
            )
            .is_ok_and(|rows| !rows.is_empty())
    }

    /// The library part of a link to this item.
    fn link_library(&self, key: &str) -> String {
        let group = self
            .db()
            .query_rows(
                "SELECT l.group_id AS group_id FROM items i JOIN libraries l ON l.id = i.library_id
                 WHERE i.key = ? AND l.type = 'group'",
                &[SqlValue::Text(key.to_owned())],
            )
            .ok()
            .and_then(|rows| rows.first().and_then(|row| row.get_i64("group_id")));
        match group {
            Some(id) => format!("groups/{id}"),
            None => "library".to_owned(),
        }
    }

    /// Copy the link that opens a file at one of its annotations.
    pub fn copy_annotation_link(
        &mut self,
        file: &str,
        annotation: &str,
        cx: &mut Context<Self>,
    ) {
        // The file can hold annotations that the library does not know.
        if !matches!(annotation_owner(self.db(), annotation), Ok(Some(owner)) if owner == file) {
            self.toast(
                "This annotation has no link",
                Some("It is in the PDF file, but not in your library.".to_owned()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        let link = format!(
            "zinc://open-file/{}/items/{file}?annotation={annotation}",
            self.link_library(file)
        );
        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
        self.toast("Copied link", Some(link), ToastKind::Success, cx);
    }

    pub(super) fn copy_zinc_links(&mut self, keys: &[String], cx: &mut Context<Self>) {
        let links: Vec<String> = keys.iter().map(|key| self.zinc_link(key)).collect();
        let title = match links.len() {
            0 => return,
            1 => "Copied link".to_owned(),
            n => format!("Copied {n} links"),
        };
        let first = links.first().cloned();
        cx.write_to_clipboard(ClipboardItem::new_string(links.join("\n")));
        self.toast(title, first, ToastKind::Success, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(key: &str, open: bool, page: Option<usize>) -> Option<ZincLink> {
        Some(ZincLink {
            item: LinkItem::Key(key.into()),
            open,
            page,
            annotation: None,
        })
    }

    #[test]
    fn reads_citation_keys() {
        for (text, wanted, wanted_group) in [
            ("zinc://select/library/items/@miller2025", "miller2025", None),
            ("zinc://select/items/@miller2025", "miller2025", None),
            ("zinc://select/items/%40miller%3A2025", "miller:2025", None),
            ("zinc://open-pdf/groups/42/items/@m%C3%BCller_2025?page=2", "müller_2025", Some(42)),
        ] {
            let item = LinkItem::CitationKey {
                key: wanted.into(),
                group: wanted_group,
            };
            assert_eq!(parse_zinc_link(text).map(|link| link.item), Some(item), "{text}");
        }
    }

    #[test]
    fn reads_the_forms_of_zoteros_links() {
        for (text, wanted) in [
            ("zinc://select/library/items/ABCD1234", link("ABCD1234", false, None)),
            (" ZINC://select/library/items/ABCD1234/ ", link("ABCD1234", false, None)),
            ("zinc://select/groups/42/items/ABCD1234", link("ABCD1234", false, None)),
            ("zinc://open-pdf/library/items/ABCD1234", link("ABCD1234", true, None)),
            ("zinc://open-file/library/items/ABCD1234", link("ABCD1234", true, None)),
            ("zinc://open-file/groups/42/items/ABCD1234?page=3", link("ABCD1234", true, Some(3))),
            ("zinc://select/items/ABCD1234", link("ABCD1234", false, None)),
            ("zinc://open-pdf/items/ABCD1234?page=3", link("ABCD1234", true, Some(3))),
            (
                "zinc://open-pdf/groups/42/items/ABCD1234?annotation=EFGH5678&page=3",
                link("ABCD1234", true, Some(3)).map(|link| ZincLink {
                    annotation: Some("EFGH5678".into()),
                    ..link
                }),
            ),
            ("zinc://open-pdf/library/items/ABCD1234?annotation=../x", link("ABCD1234", true, None)),
            ("zinc://select/library/items/ABCD1234?page=3", link("ABCD1234", false, None)),
            ("zinc://open-pdf/library/items/ABCD1234?page=0", link("ABCD1234", true, None)),
            ("zinc://open-pdf/library/items/ABCD1234?page=iv", link("ABCD1234", true, None)),
        ] {
            assert_eq!(parse_zinc_link(text), wanted, "{text}");
        }
    }

    #[test]
    fn refuses_everything_else() {
        for text in [
            "",
            "zinc://",
            "zotero://select/library/items/ABCD1234",
            "https://example.org/select/library/items/ABCD1234",
            "zinc://select/library/items/",
            "zinc://select/library/items/../x",
            "zinc://select/library/items/AB%2FCD",
            "zinc://select/groups/x/items/ABCD1234",
            "zinc://select/library/collections/ABCD1234",
            "zinc://delete/library/items/ABCD1234",
            "zinc://select/items/@",
        ] {
            assert_eq!(parse_zinc_link(text), None, "{text}");
        }
    }
}
