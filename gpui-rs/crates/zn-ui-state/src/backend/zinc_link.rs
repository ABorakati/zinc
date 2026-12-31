//! `zinc://` links to items, files, collections and saved searches, in the form of Zotero's `zotero://` links:
//!
//! - `zinc://select/library/items/<KEY>` selects an item;
//! - `zinc://open-file/library/items/<KEY>?page=<N>` opens a file, or the main file of an item;
//! - `open-pdf` is Zotero's name for `open-file`, so that its links work with only the scheme changed;
//! - `?annotation=<KEY>` goes to a highlight or another annotation in the file;
//! - `zinc://select/library/collections/<KEY>` and `zinc://select/library/searches/<KEY>` show a
//!   collection or a saved search; with `/items/<KEY>` after it, they select the item there;
//! - `groups/<ID>` in place of `library` names a group library;
//! - `@<citation key>` can stand in place of `<KEY>`, as with Better BibTeX for Zotero;
//! - `library` can be left out: `zinc://select/items/<KEY>`.

use gpui::{ClipboardItem, Context};
use zn_base::traits::{SqlBackend, SqlValue};
#[cfg(not(target_arch = "wasm32"))]
use zn_db::db::rusqlite_backend::RusqliteBackend;
use zn_db::db::annotations::annotation_owner;
use zn_db::db::libraries::USER_LIBRARY;
use zn_doc_cite::universal_cite::{percent_decode_component, percent_encode_component};
use zn_services::bbt_service::items_for_citekey;

use crate::attachment_kind::{AttachmentKind, classify_attachment};
use crate::types::{ActiveTab, LibraryView, MenuAction, PopupMenuItem, ToastKind};

use super::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkItem {
    /// A key is unique in the whole library file.
    Key(String),
    /// A citation key belongs to one library.
    CitationKey(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZincLink {
    /// The number of the group library, or `None` for My Library.
    pub group: Option<i64>,
    /// The collection or saved search to show. A link has this, an item, or both.
    pub view: Option<LibraryView>,
    pub item: Option<LinkItem>,
    /// Open the file, not only select the item.
    pub open: bool,
    /// The page to open, counted from 1.
    pub page: Option<usize>,
    /// The key of the annotation to go to.
    pub annotation: Option<String>,
}

fn is_plain_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The `zinc://` form of a link in a note that leads to something in the library. Notes from Zotero have `zotero://`.
pub fn as_zinc_link(link: &str) -> Option<String> {
    let link = link.trim();
    let (scheme, rest) = link.split_once("://")?;
    if scheme.eq_ignore_ascii_case("zinc") {
        return Some(link.to_owned());
    }
    let zinc = format!("zinc://{rest}");
    (scheme.eq_ignore_ascii_case("zotero") && parse_zinc_link(&zinc).is_some()).then_some(zinc)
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
    let (action, group, target) = match parts.as_slice() {
        [action, "library", target @ ..] => (*action, None, target),
        [action, "groups", group, target @ ..] => (*action, Some(group.parse().ok()?), target),
        [action, target @ ..] => (*action, None, target),
        [] => return None,
    };
    let (view, key) = match target {
        ["items", key] => (None, Some(*key)),
        [kind, view, rest @ ..] if is_plain_key(view) => {
            let view = match *kind {
                "collections" => LibraryView::Collection((*view).to_owned()),
                "searches" => LibraryView::SavedSearch((*view).to_owned()),
                _ => return None,
            };
            match rest {
                [] => (Some(view), None),
                ["items", key] => (Some(view), Some(*key)),
                _ => return None,
            }
        }
        _ => return None,
    };
    let open = match action {
        "select" => false,
        // Zotero says `open-pdf` for every kind of file.
        "open-file" | "open-pdf" => true,
        _ => return None,
    };
    let item = match key {
        // There is no file to open.
        None if open => return None,
        None => None,
        Some(key) => {
            let key = percent_decode_component(key);
            Some(match key.strip_prefix('@') {
                Some("") => return None,
                Some(key) => LinkItem::CitationKey(key.to_owned()),
                None if !is_plain_key(&key) => return None,
                None => LinkItem::Key(key),
            })
        }
    };
    let value = |name: &str| {
        let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
        pairs.find(|(key, _)| open && *key == name).map(|(_, value)| value)
    };
    let page = value("page").and_then(|page| page.parse().ok()).filter(|page| *page > 0);
    // An annotation that another program made can have any text as its key.
    let annotation = value("annotation").map(percent_decode_component).filter(|key| !key.is_empty());
    Some(ZincLink {
        group,
        view,
        item,
        open,
        page,
        annotation,
    })
}

fn library_of_link(db: &dyn SqlBackend, group: Option<i64>) -> Option<i64> {
    let Some(group) = group else { return Some(USER_LIBRARY) };
    db.query_rows(
        "SELECT id FROM libraries WHERE type = 'group' AND group_id = ?",
        &[SqlValue::Integer(group)],
    )
    .ok()?
    .first()?
    .get_i64("id")
}

/// The key of the item with this citation key. Of several, a pinned citation key goes first.
fn item_with_citation_key(db: &dyn SqlBackend, key: &str, group: Option<i64>) -> Option<String> {
    let library_id = library_of_link(db, group)?;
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

/// The library in which a link shows a collection or a saved search, when it exists.
fn library_of_view(db: &dyn SqlBackend, view: &LibraryView, group: Option<i64>) -> Option<i64> {
    let (sql, key) = match view {
        LibraryView::Collection(key) => ("SELECT library_id FROM collections WHERE key = ?", key),
        // A saved search can run in every library, so the link says in which one.
        LibraryView::SavedSearch(key) => ("SELECT NULL AS library_id FROM saved_searches WHERE key = ?", key),
        _ => return None,
    };
    let rows = db.query_rows(sql, &[SqlValue::Text(key.clone())]).ok()?;
    rows.first()?.get_i64("library_id").or_else(|| library_of_link(db, group))
}

/// The menu entry that copies the link of a collection or a saved search. The browser version does
/// not open `zinc://` links.
pub fn copy_view_link_entry(view: LibraryView) -> Option<PopupMenuItem> {
    (!cfg!(target_arch = "wasm32")).then(|| PopupMenuItem::Action {
        label: zn_ui_theme::tr(zn_i18n::MsgId::ItemMenuCopyLink).to_string(),
        icon: Some("link".into()),
        shortcut: None,
        checked: false,
        danger: false,
        disabled: false,
        action: MenuAction::CopyViewLink(view),
    })
}

impl AppState {
    /// Follow a `zinc://` link and bring the window to the front.
    pub fn open_zinc_link(&mut self, link: &str, cx: &mut Context<Self>) {
        self.follow_zinc_link(link, None, cx);
    }

    /// Select an item of any library. A file or note of a paper is shown in the item pane.
    pub(super) fn show_item(&mut self, key: &str, cx: &mut Context<Self>) {
        let link = format!("zinc://select/{}/items/{key}", self.link_library("items", key));
        self.open_zinc_link(&link, cx);
    }

    /// `looked_up` is the item of the link's citation key, when it was looked up off the UI thread.
    fn follow_zinc_link(&mut self, link: &str, looked_up: Option<Option<String>>, cx: &mut Context<Self>) {
        self.services_rt.pending_reveal_activate = true;
        cx.notify();
        let Some(wanted) = parse_zinc_link(link) else {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastCannotOpenLink).to_string(),
                Some(link.chars().take(200).collect()),
                ToastKind::Error,
                cx,
            );
            return;
        };
        let place = match &wanted.view {
            None => None,
            Some(view) => match library_of_view(self.db(), view, wanted.group) {
                Some(library_id) => Some((library_id, view.clone())),
                // The item can still be selected.
                None if wanted.item.is_some() => None,
                None => {
                    let title = match view {
                        LibraryView::SavedSearch(_) => "The saved search of this link is not in your library",
                        _ => "The collection of this link is not in your library",
                    };
                    self.toast(title, Some(link.chars().take(200).collect()), ToastKind::Error, cx);
                    return;
                }
            },
        };
        let Some(item) = &wanted.item else {
            if let Some((library_id, view)) = place {
                self.unfold_sidebar_to(library_id, &view);
                self.switch_library(library_id, view, cx);
            }
            return;
        };
        let key = match item {
            LinkItem::Key(key) => Some(key.clone()),
            LinkItem::CitationKey(key) => {
                // The lookup first stores citation keys that are not made yet, which takes long
                // in a large library.
                #[cfg(not(target_arch = "wasm32"))]
                if looked_up.is_none() && self.async_ui_ops_ok() {
                    self.look_up_link_item(link.to_owned(), key.clone(), wanted.group, cx);
                    return;
                }
                looked_up.unwrap_or_else(|| {
                    let found = item_with_citation_key(self.db(), key, wanted.group);
                    self.services.acknowledge_db_self_write();
                    found
                })
            }
        };
        let Some((key, target)) = key.and_then(|key| Some((key.clone(), link_target(self.db(), &key)?)))
        else {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastLinkItemNotInLib).to_string(),
                Some(link.chars().take(200).collect()),
                ToastKind::Error,
                cx,
            );
            return;
        };
        // An item of another library is not in this collection.
        let view = place.filter(|(library_id, _)| *library_id == target.library_id).map(|(_, view)| view);
        if target.library_id != self.library_id {
            let view = view.clone().unwrap_or(LibraryView::MyLibrary);
            self.unfold_sidebar_to(target.library_id, &view);
            self.switch_library(target.library_id, view, cx);
        }
        if let Some(view) = view {
            // The list is loaded at once: the item is looked up in it, and in the whole library
            // only when it is no longer there.
            self.unfold_sidebar_to(target.library_id, &view);
            if let LibraryView::Collection(key) = &view {
                self.record_recent_collection(key);
            }
            self.selected_views.clear();
            self.view = view;
            self.reload_items_sync();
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
        if wanted.open {
            // Without a page, this also forgets a place that an earlier action left behind.
            let tab = open.clone().filter(|key| key != "primary");
            self.pending_reader_jump =
                wanted.page.map(|page| (tab.unwrap_or_else(|| target.root.clone()), page - 1, None));
        }
        self.extra.pending_reader_annotation =
            open.clone().filter(|key| key != "primary").zip(wanted.annotation.clone());
        self.extra.pending_link_child = target
            .child
            .filter(|_| !wanted.open)
            .map(|(child, item_type)| (target.root.clone(), child, item_type));
        if self.reveal_item_when_loaded(&target.root, open, cx) {
            if wanted.open {
                self.keep_place_for_the_open_pdf(wanted.annotation);
            }
            self.show_linked_child(&target.root);
        }
    }

    /// Find the item of a citation key in the background, then follow the link.
    #[cfg(not(target_arch = "wasm32"))]
    fn look_up_link_item(&mut self, link: String, key: String, group: Option<i64>, cx: &mut Context<Self>) {
        let db_path = self.db_path.clone();
        cx.spawn(async move |this, cx| {
            let lookup_path = db_path.clone();
            let found = cx
                .background_executor()
                .spawn(async move {
                    let db = RusqliteBackend::open_existing(&lookup_path).ok()?;
                    item_with_citation_key(&db, &key, group)
                })
                .await;
            // Without an app there is nothing left to show.
            _ = this.update(cx, |st, cx| {
                if st.db_path == db_path {
                    st.services.acknowledge_db_self_write();
                    st.follow_zinc_link(&link, Some(found), cx);
                }
            });
        })
        .detach();
    }

    /// After a link selected this paper: show the file or the note that the link names in the item pane.
    pub(super) fn show_linked_child(&mut self, paper: &str) {
        let Some((root, child, item_type)) = self.extra.pending_link_child.take() else { return };
        if root != paper {
            return;
        }
        self.right_open = true;
        let section = if item_type == "note" { "notes" } else { "attachments" };
        self.pending_section_jump = Some((root, section.into()));
        if item_type == "note" {
            self.editing_note_key = Some(child);
        } else {
            self.pending_attachment_jump = Some(child);
        }
    }

    /// Open the section of this view, and the collections above it, so that the sidebar shows it.
    fn unfold_sidebar_to(&mut self, library_id: i64, view: &LibraryView) {
        self.groups_section_open |= library_id != USER_LIBRARY;
        self.searches_section_open |= matches!(view, LibraryView::SavedSearch(_));
        let LibraryView::Collection(key) = view else { return };
        self.collections_section_open = true;
        let above = self.db().query_rows(
            "WITH RECURSIVE above(key) AS (
                 SELECT parent_key FROM collections WHERE key = ?
                 UNION SELECT c.parent_key FROM collections c JOIN above ON c.key = above.key
             ) SELECT key FROM above WHERE COALESCE(key, '') <> ''",
            &[SqlValue::Text(key.clone())],
        );
        for row in above.unwrap_or_default() {
            self.expanded_collections.extend(row.get_str("key").map(str::to_owned));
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
        format!("zinc://{action}/{}/items/{key}", self.link_library("items", key))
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

    /// The library part of a link to this row of `items` or `collections`.
    fn link_library(&self, table: &'static str, key: &str) -> String {
        let group = self
            .db()
            .query_rows(
                &format!(
                    "SELECT l.group_id AS group_id FROM {table} t JOIN libraries l ON l.id = t.library_id
                     WHERE t.key = ? AND l.type = 'group'"
                ),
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
                zn_i18n::t(zn_i18n::MsgId::ToastAnnotHasNoLink).to_string(),
                Some(zn_i18n::t(zn_i18n::MsgId::ToastAnnotNotInLib).to_string().to_owned()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        let link = format!(
            "zinc://open-file/{}/items/{file}?annotation={}",
            self.link_library("items", file),
            percent_encode_component(annotation)
        );
        cx.write_to_clipboard(ClipboardItem::new_string(link));
    }

    /// Copy the link of a collection or a saved search.
    pub(super) fn copy_view_link(&mut self, view: &LibraryView, cx: &mut Context<Self>) {
        let link = match view {
            LibraryView::Collection(key) => {
                format!("zinc://select/{}/collections/{key}", self.link_library("collections", key))
            }
            LibraryView::SavedSearch(key) => {
                let library = self.libraries.iter().find(|library| library.id == self.library_id);
                let library = match library.and_then(|library| library.group_id) {
                    Some(id) => format!("groups/{id}"),
                    None => "library".to_owned(),
                };
                format!("zinc://select/{library}/searches/{key}")
            }
            _ => return,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(link));
    }

    pub(super) fn copy_zinc_links(&mut self, keys: &[String], cx: &mut Context<Self>) {
        let links: Vec<String> = keys.iter().map(|key| self.zinc_link(key)).collect();
        if links.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(links.join("\n")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(key: &str, open: bool, page: Option<usize>) -> Option<ZincLink> {
        Some(ZincLink {
            group: None,
            view: None,
            item: Some(LinkItem::Key(key.into())),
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
            let link = parse_zinc_link(text).expect(text);
            assert_eq!(link.item, Some(LinkItem::CitationKey(wanted.into())), "{text}");
            assert_eq!(link.group, wanted_group, "{text}");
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
            (
                "zinc://open-file/library/items/ABCD1234?annotation=3f2a-9c%261%C3%BC",
                link("ABCD1234", true, None).map(|link| ZincLink {
                    annotation: Some("3f2a-9c&1ü".into()),
                    ..link
                }),
            ),
            ("zinc://open-file/library/items/ABCD1234?annotation=", link("ABCD1234", true, None)),
            ("zinc://select/library/items/ABCD1234?page=3", link("ABCD1234", false, None)),
            ("zinc://open-pdf/library/items/ABCD1234?page=0", link("ABCD1234", true, None)),
            ("zinc://open-pdf/library/items/ABCD1234?page=iv", link("ABCD1234", true, None)),
        ] {
            let group = text.contains("/groups/42/").then_some(42);
            assert_eq!(parse_zinc_link(text), wanted.map(|link| ZincLink { group, ..link }), "{text}");
        }
    }

    #[test]
    fn reads_collections_and_saved_searches() {
        let collection = || Some(LibraryView::Collection("COLL2345".into()));
        let search = || Some(LibraryView::SavedSearch("SRCH2345".into()));
        let item = || Some(LinkItem::Key("ABCD1234".into()));
        for (text, view, item, open) in [
            ("zinc://select/library/collections/COLL2345", collection(), None, false),
            ("zinc://select/collections/COLL2345/", collection(), None, false),
            ("zinc://select/groups/42/collections/COLL2345", collection(), None, false),
            ("zinc://select/library/collections/COLL2345/items/ABCD1234", collection(), item(), false),
            ("zinc://open-pdf/library/collections/COLL2345/items/ABCD1234", collection(), item(), true),
            ("zinc://select/library/searches/SRCH2345", search(), None, false),
            ("zinc://select/groups/42/searches/SRCH2345", search(), None, false),
            ("zinc://select/library/searches/SRCH2345/items/ABCD1234", search(), item(), false),
        ] {
            let group = text.contains("/groups/42/").then_some(42);
            let wanted = ZincLink { group, view, item, open, page: None, annotation: None };
            assert_eq!(parse_zinc_link(text), Some(wanted), "{text}");
        }
    }

    #[test]
    fn a_link_in_a_note_can_be_from_zotero() {
        let item = "select/library/items/ABCD1234";
        for scheme in ["zinc", "zotero", "ZOTERO"] {
            assert_eq!(as_zinc_link(&format!("{scheme}://{item}")).and_then(|l| parse_zinc_link(&l)), parse_zinc_link(&format!("zinc://{item}")));
        }
        assert_eq!(as_zinc_link("https://example.org/select/library/items/ABCD1234"), None);
        assert_eq!(as_zinc_link("zotero://debug"), None);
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
            "zinc://select/library/collections/",
            "zinc://select/library/collections/..",
            "zinc://select/library/collections/COLL2345/items",
            "zinc://select/library/collections/COLL2345/collections/COLL2346",
            "zinc://select/library/tags/COLL2345",
            "zinc://open-file/library/collections/COLL2345",
            "zinc://delete/library/items/ABCD1234",
            "zinc://select/items/@",
        ] {
            assert_eq!(parse_zinc_link(text), None, "{text}");
        }
    }
}
