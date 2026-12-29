//! The item right-click menu entries the old app had and the list menu lacked
//! (`gpui-ui/src/cards/menus.ts`): Open, Locate, References…, Mark as Read / Unread, Show in
//! collection…, Add to collection, My Publications, Create Bibliography from Items…,
//! Export Item(s)… and Move to Storage Folder, plus the Locate engines the Locate menu reads.
//!
//! Submenus (`ExtraAction::Enter`) open as cascading popout panels beside their parent entry
//! (`OpenMenu::submenus`). Every entry runs through one [`MenuAction::Extra`] arm, so the
//! shared action list stays small.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use gpui::{AsyncApp, WeakEntity};
use gpui::{Context, Keystroke};
use serde_json::{Map, Value};
use zn_db::db::collections::Collection;
use zn_db::db::items::{ItemDetail, ItemSummary, patch_item};
use zn_db::db::libraries::USER_LIBRARY;

use super::{AppState, CitationCopy};
use crate::locate::{
    LocateEngine, LocateEntry, LocateItem, LocateTarget, default_engines, locate_entries,
    move_engine, parse_open_search, upsert_engine,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::locate::{merge_engines, parse_zotero_engines};
use crate::types::{
    ActiveDialog, ActiveTab, AttachForm, LibraryView, MenuAction, OpenMenu, OpenSubmenu,
    PopupMenuItem, ToastKind,
};

/// Opens a web address instead of the browser (tests only).
pub type UrlOpenHook = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
/// Starts an app with a file: the app, then the file (tests only).
pub type AppOpenHook =
    Arc<dyn Fn(&std::path::Path, &std::path::Path) -> Result<(), String> + Send + Sync>;
/// Replaces fetching an OpenSearch description: address in, document text out (tests only).
pub type LocateFetchHook = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// What the item menu extras remember between menu clicks.
#[derive(Default)]
pub struct ExtraState {
    /// The person's Locate engines, in menu order.
    pub locate_engines: Vec<LocateEngine>,
    locate_path: Option<PathBuf>,
    /// A new engine is being fetched from its address.
    pub locate_adding: bool,
    /// A reader tab that should open on this sidebar tab: `(attachment key, tab id)`.
    pub pending_reader_sidebar: Option<(String, String)>,
    /// A reader tab that should go to this annotation: `(attachment key, annotation key)`.
    pub pending_reader_annotation: Option<(String, String)>,
    /// The file or note of a `zinc://` link, shown once its paper is selected: the paper, the child and its type.
    pub(super) pending_link_child: Option<(String, String, String)>,
    /// The attachment or note that the menu of its row in the list has just moved to the Trash: the item pane then
    /// follows to its neighbour.
    pub trashed_child: Option<String>,
    #[doc(hidden)]
    pub url_open_hook: Option<UrlOpenHook>,
    #[doc(hidden)]
    pub app_open_hook: Option<AppOpenHook>,
    #[doc(hidden)]
    pub locate_fetch_hook: Option<LocateFetchHook>,
}

impl ExtraState {
    /// Load the engines the person saved, or Zotero's default set.
    pub fn open(is_demo: bool) -> Self {
        let path = if is_demo { None } else { locate_engines_path() };
        let engines = path
            .as_deref()
            .and_then(load_engines)
            .unwrap_or_else(default_engines);
        Self {
            locate_engines: engines,
            locate_path: path,
            ..Default::default()
        }
    }

    /// Use another engines file (tests only).
    #[doc(hidden)]
    pub fn with_engines_file(path: PathBuf) -> Self {
        let engines = load_engines(&path).unwrap_or_else(default_engines);
        Self {
            locate_engines: engines,
            locate_path: Some(path),
            ..Default::default()
        }
    }

    fn save(&self) {
        let Some(path) = &self.locate_path else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(text) = serde_json::to_string_pretty(&self.locate_engines) {
                let _ = std::fs::write(path, text);
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = path;
    }
}

fn locate_engines_path() -> Option<PathBuf> {
    super::platform_config_dir("zotero-next-gpui").map(|dir| dir.join("locate-engines.json"))
}

#[cfg(not(target_arch = "wasm32"))]
fn load_engines(path: &std::path::Path) -> Option<Vec<LocateEngine>> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut engines: Vec<LocateEngine> = serde_json::from_str(&text).ok()?;
    engines.retain(|e| !e.name.trim().is_empty() && !e.url_template.trim().is_empty());
    Some(engines)
}

#[cfg(target_arch = "wasm32")]
fn load_engines(_path: &std::path::Path) -> Option<Vec<LocateEngine>> {
    None
}

/// What an extra item menu entry does.
#[derive(Debug, Clone)]
pub enum ExtraAction {
    /// Open a submenu: it replaces the menu and starts with "Back".
    Enter(Vec<PopupMenuItem>),
    /// Replace the menu with these entries ("Back" uses it).
    Replace(Vec<PopupMenuItem>),
    /// Open the item's best file, else its link, else its DOI.
    OpenItem(String),
    /// Open a web address in the browser.
    OpenUrl(String),
    /// Open one attachment of an item, in a tab with this title.
    OpenAttachment {
        key: String,
        title: String,
        parent_key: String,
    },
    /// Open the file of one attachment in the app that the computer uses for it.
    OpenInDefaultApp(String),
    /// Open an attachment in Zinc's reader, whatever "Open PDFs with" says.
    OpenInZinc {
        key: String,
        title: String,
        parent_key: String,
    },
    /// Move one attachment or note to the Trash, from the menu of its row in the list.
    TrashChild(String),
    AddToCollection {
        keys: Vec<String>,
        collection: String,
    },
    ShowInCollection(String),
    MarkRead {
        keys: Vec<String>,
        read: bool,
    },
    SetInPublications {
        keys: Vec<String>,
        publish: bool,
    },
    CreateBibliography(Vec<String>),
    ExportItems(Vec<String>),
    /// Open the item's PDF with the References sidebar tab showing.
    ShowReferences(String),
    /// Move (or copy, as Settings says) the files into the storage folder.
    MoveToStorage(Vec<String>),
    /// "Add Note": a new child note on the item, open for typing.
    AddNote(String),
    /// "Add to AI Chat": attach these items to the next question.
    AddToAiChat(Vec<String>),
    /// "Attach File…", "Link to File…" and "Attach Link to URI…": show this attach form in the item pane.
    ShowAttachForm(String, AttachForm),
}

fn act(label: impl Into<String>, icon: &str, disabled: bool, action: MenuAction) -> PopupMenuItem {
    PopupMenuItem::Action {
        label: label.into(),
        icon: Some(icon.to_owned()),
        shortcut: None,
        checked: false,
        danger: false,
        disabled,
        action,
    }
}

fn extra(action: ExtraAction) -> MenuAction {
    MenuAction::Extra(action)
}

fn is_regular_type(item_type: &str) -> bool {
    !matches!(item_type, "attachment" | "note" | "annotation")
}

/// Compare names the way a person reads them: capitals ignored, numbers by value.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    fn chunks(s: &str) -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in s.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((d, text)) if *d == digit => text.extend(c.to_lowercase()),
                _ => out.push((digit, c.to_lowercase().collect())),
            }
        }
        out
    }
    let (ca, cb) = (chunks(a), chunks(b));
    for (x, y) in ca.iter().zip(cb.iter()) {
        let ord = if x.0 && y.0 {
            let (nx, ny) = (x.1.trim_start_matches('0'), y.1.trim_start_matches('0'));
            nx.len().cmp(&ny.len()).then_with(|| nx.cmp(ny))
        } else {
            x.1.cmp(&y.1)
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    ca.len().cmp(&cb.len())
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl AppState {
    // ------------------------------------------------------------------ menu building

    fn extra_detail(&self, key: &str) -> Option<ItemDetail> {
        super::item_detail_in(&*self.db, key, self.attachments_base_dir.as_deref())
    }

    /// "Open PDF" is built by the list for an item with a file. An item without one gets "View
    /// Online" when it has a web address (its own, its DOI or a linked address), else a plain "Open".
    pub fn item_menu_open_entry(&self, item: &ItemSummary) -> PopupMenuItem {
        let detail = self.extra_detail(&item.key);
        let online = detail.as_ref().is_some_and(|d| {
            crate::locate::view_online_url(&LocateItem::from_data(&d.data)).is_some()
                || d.children.iter().any(|c| {
                    c.item_type == "attachment" && c.link_mode.as_deref() == Some("linked_url")
                })
        });
        act(
            if online { "View Online" } else { "Open" },
            "book-open",
            false,
            extra(ExtraAction::OpenItem(item.key.clone())),
        )
    }

    /// The "Locate ›" submenu.
    pub fn item_menu_locate_entry(&self, item: &ItemSummary) -> PopupMenuItem {
        let detail = self.extra_detail(&item.key);
        let locate = self.locate_menu_items(detail.as_ref());
        act(
            "Locate ›",
            "globe",
            false,
            extra(ExtraAction::Enter(locate)),
        )
    }

    /// "References…" for a single regular item that is not in the Trash.
    pub fn item_menu_references_entry(
        &self,
        item: &ItemSummary,
        keys: &[String],
    ) -> Option<PopupMenuItem> {
        (keys.len() == 1 && is_regular_type(&item.item_type) && self.view != LibraryView::Trash)
            .then(|| {
                act(
                    "References…",
                    "library",
                    false,
                    extra(ExtraAction::ShowReferences(item.key.clone())),
                )
            })
    }

    /// "Add Note" for a single regular item in a library that can be changed.
    pub fn item_menu_add_note_entry(
        &self,
        item: &ItemSummary,
        keys: &[String],
    ) -> Option<PopupMenuItem> {
        (keys.len() == 1 && is_regular_type(&item.item_type) && self.view != LibraryView::Trash)
            .then(|| {
                act(
                    "Add Note",
                    "file-text",
                    self.is_active_library_readonly(),
                    extra(ExtraAction::AddNote(item.key.clone())),
                )
            })
    }

    /// "Add Attachment ›": a file or a link, for a single regular item.
    pub fn item_menu_add_attachment_entry(
        &self,
        item: &ItemSummary,
        keys: &[String],
    ) -> Option<PopupMenuItem> {
        if keys.len() != 1 || !is_regular_type(&item.item_type) || self.view == LibraryView::Trash {
            return None;
        }
        let read_only = self.is_active_library_readonly();
        let choices = vec![
            act(
                "Attach File…",
                "paperclip",
                false,
                extra(ExtraAction::ShowAttachForm(
                    item.key.clone(),
                    AttachForm::StoredFile,
                )),
            ),
            act(
                "Link to File…",
                "file-input",
                false,
                extra(ExtraAction::ShowAttachForm(
                    item.key.clone(),
                    AttachForm::LinkedFile,
                )),
            ),
            act(
                "Attach Link to URI…",
                "link",
                false,
                extra(ExtraAction::ShowAttachForm(
                    item.key.clone(),
                    AttachForm::WebLink,
                )),
            ),
        ];
        Some(act(
            "Add Attachment ›",
            "paperclip",
            read_only,
            if read_only {
                MenuAction::Noop
            } else {
                extra(ExtraAction::Enter(choices))
            },
        ))
    }

    /// Mark as Read and Mark as Unread.
    pub fn item_menu_mark_read_entries(&self, keys: &[String]) -> Vec<PopupMenuItem> {
        vec![
            act(
                "Mark as Read",
                "check",
                false,
                extra(ExtraAction::MarkRead {
                    keys: keys.to_vec(),
                    read: true,
                }),
            ),
            act(
                "Mark as Unread",
                "circle-dot",
                false,
                extra(ExtraAction::MarkRead {
                    keys: keys.to_vec(),
                    read: false,
                }),
            ),
        ]
    }

    /// "Show in collection… ›": the collections the item is in.
    pub fn item_menu_show_in_collection_entry(&self, item: &ItemSummary) -> PopupMenuItem {
        let detail = self.extra_detail(&item.key);
        let mine: HashSet<String> = detail
            .as_ref()
            .map(|d| d.collections.iter().cloned().collect())
            .unwrap_or_default();
        let shown = self.collections_in_item(&mine);
        act(
            "Show in collection… ›",
            "folder-search",
            shown.is_empty(),
            if shown.is_empty() {
                MenuAction::Noop
            } else {
                extra(ExtraAction::Enter(shown))
            },
        )
    }

    /// "Add to collection ›": the collection tree. One item shows which collections it is
    /// already in (ticked); several can all be picked.
    pub fn item_menu_add_to_collection_entry(
        &self,
        item: &ItemSummary,
        keys: &[String],
    ) -> PopupMenuItem {
        let in_trash = self.view == LibraryView::Trash;
        let read_only = self.is_active_library_readonly();
        let already: HashSet<String> = if keys.len() == 1 {
            self.extra_detail(&item.key)
                .map(|d| d.collections.iter().cloned().collect())
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        let tree = self.collection_tree_menu(keys, &already);
        let disabled = in_trash || read_only;
        act(
            "Add to collection ›",
            "folder-input",
            disabled,
            if disabled || tree.is_empty() {
                MenuAction::Noop
            } else {
                extra(ExtraAction::Enter(tree))
            },
        )
    }

    /// "Show in My Publications" / "Remove from My Publications".
    pub fn item_menu_publications_entry(
        &self,
        item: &ItemSummary,
        keys: &[String],
    ) -> Option<PopupMenuItem> {
        if self.view == LibraryView::Trash
            || !is_regular_type(&item.item_type)
            || self.library_id != USER_LIBRARY
        {
            return None;
        }
        let read_only = self.is_active_library_readonly();
        let published = self.view == LibraryView::Publications
            || self
                .extra_detail(&item.key)
                .as_ref()
                .and_then(|d| d.data.get("inPublications"))
                .and_then(Value::as_bool)
                == Some(true);
        Some(if published {
            act(
                "Remove from My Publications",
                "book-x",
                read_only,
                extra(ExtraAction::SetInPublications {
                    keys: keys.to_vec(),
                    publish: false,
                }),
            )
        } else {
            act(
                "Show in My Publications",
                "book-marked",
                read_only,
                extra(ExtraAction::SetInPublications {
                    keys: keys.to_vec(),
                    publish: true,
                }),
            )
        })
    }

    /// "Create Bibliography from Items…".
    pub fn item_menu_create_bibliography_entry(&self, keys: &[String]) -> PopupMenuItem {
        act(
            "Create Bibliography from Items…",
            "book-marked",
            false,
            extra(ExtraAction::CreateBibliography(keys.to_vec())),
        )
    }

    /// "Export Item…" / "Export N Items…".
    pub fn item_menu_export_entry(&self, keys: &[String]) -> PopupMenuItem {
        let n = keys.len();
        act(
            if n > 1 {
                format!("Export {n} Items…")
            } else {
                "Export Item…".to_owned()
            },
            "download",
            false,
            extra(ExtraAction::ExportItems(keys.to_vec())),
        )
    }

    /// "Move to Storage Folder" / "Copy to Storage Folder", when a storage folder is set and the item has files.
    pub fn item_menu_storage_entry(
        &self,
        item: &ItemSummary,
        keys: &[String],
    ) -> Option<PopupMenuItem> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.view != LibraryView::Trash
            && self.library_id == USER_LIBRARY
            && item.attachment_count > 0
        {
            let storage = self.attachment_storage();
            if storage.dir.is_some() {
                let copying = storage.behavior == "copy";
                return Some(act(
                    if copying {
                        "Copy to Storage Folder"
                    } else {
                        "Move to Storage Folder"
                    },
                    "folder-input",
                    false,
                    extra(ExtraAction::MoveToStorage(keys.to_vec())),
                ));
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (item, keys);
        None
    }

    fn collection_path(&self, key: &str) -> String {
        let mut parts = Vec::new();
        let mut at = Some(key.to_owned());
        let mut guard = 0;
        while let Some(k) = at.take() {
            guard += 1;
            if guard > 32 {
                break;
            }
            let Some(c) = self.collections.iter().find(|c| c.key == k) else {
                break;
            };
            parts.push(c.name.clone());
            at = c.parent_key.clone();
        }
        parts.reverse();
        parts.join(" › ")
    }

    /// The collections an item is in, by name; the parent path only when two share a name.
    fn collections_in_item(&self, mine: &HashSet<String>) -> Vec<PopupMenuItem> {
        let mut found: Vec<(&Collection, String)> = self
            .collections
            .iter()
            .filter(|c| mine.contains(&c.key))
            .map(|c| (c, self.collection_path(&c.key)))
            .collect();
        found.sort_by(|a, b| natural_cmp(&a.1, &b.1));
        found
            .iter()
            .map(|(c, path)| {
                let duplicate = found.iter().filter(|(o, _)| o.name == c.name).count() > 1;
                act(
                    if duplicate {
                        path.clone()
                    } else {
                        c.name.clone()
                    },
                    "folder",
                    false,
                    extra(ExtraAction::ShowInCollection(c.key.clone())),
                )
            })
            .collect()
    }

    /// The library's collections as a menu tree (Zotero's "Add to Collection"): a collection
    /// with subcollections opens a list that starts with the collection itself. Pinned
    /// collections come first. Collections in `has` are ticked and cannot be picked again.
    fn collection_tree_menu(&self, keys: &[String], has: &HashSet<String>) -> Vec<PopupMenuItem> {
        let mut children: HashMap<Option<&str>, Vec<&Collection>> = HashMap::new();
        for c in &self.collections {
            children.entry(c.parent_key.as_deref()).or_default().push(c);
        }
        for list in children.values_mut() {
            list.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        }

        fn own(c: &Collection, keys: &[String], has: &HashSet<String>) -> PopupMenuItem {
            PopupMenuItem::Action {
                label: c.name.clone(),
                icon: Some("folder".to_owned()),
                shortcut: None,
                checked: has.contains(&c.key),
                danger: false,
                disabled: has.contains(&c.key),
                action: MenuAction::Extra(ExtraAction::AddToCollection {
                    keys: keys.to_vec(),
                    collection: c.key.clone(),
                }),
            }
        }

        fn entry(
            c: &Collection,
            children: &HashMap<Option<&str>, Vec<&Collection>>,
            keys: &[String],
            has: &HashSet<String>,
            depth: usize,
        ) -> PopupMenuItem {
            let kids = children.get(&Some(c.key.as_str()));
            match kids {
                Some(kids) if !kids.is_empty() && depth < 16 => {
                    let mut list = vec![own(c, keys, has), PopupMenuItem::Separator];
                    list.extend(
                        kids.iter()
                            .map(|k| entry(k, children, keys, has, depth + 1)),
                    );
                    act(
                        format!("{} ›", c.name),
                        "folder",
                        false,
                        MenuAction::Extra(ExtraAction::Enter(list)),
                    )
                }
                _ => own(c, keys, has),
            }
        }

        let mut out = Vec::new();
        let pinned: Vec<&Collection> = self
            .collection_styles
            .pins
            .iter()
            .filter_map(|k| self.collections.iter().find(|c| &c.key == k))
            .collect();
        if !pinned.is_empty() {
            out.push(PopupMenuItem::Heading("Pinned".to_owned()));
            out.extend(pinned.iter().map(|c| own(c, keys, has)));
            out.push(PopupMenuItem::Separator);
        }
        if let Some(roots) = children.get(&None) {
            out.extend(roots.iter().map(|c| entry(c, &children, keys, has, 0)));
        }
        out
    }

    // ------------------------------------------------------------------ Locate

    /// The entries of the Locate menu for an item, and where the engines start (after a divider).
    pub fn locate_entries_for(&self, detail: &ItemDetail) -> (Vec<LocateEntry>, usize) {
        let item = LocateItem::from_data(&detail.data);
        locate_entries(
            &item,
            locate_file_key(detail).as_deref(),
            &self.openurl_resolver,
            &self.extra.locate_engines,
        )
    }

    pub fn locate_menu_items(&self, detail: Option<&ItemDetail>) -> Vec<PopupMenuItem> {
        let Some(detail) = detail else {
            return vec![act("Nothing to look up", "globe", true, MenuAction::Noop)];
        };
        let (entries, separator) = self.locate_entries_for(detail);
        let mut out = Vec::with_capacity(entries.len() + 1);
        for (i, entry) in entries.into_iter().enumerate() {
            if i == separator && i > 0 {
                out.push(PopupMenuItem::Separator);
            }
            let (disabled, action) = match entry.target {
                Some(LocateTarget::Url(url)) => (false, extra(ExtraAction::OpenUrl(url))),
                Some(LocateTarget::ShowFile(key)) => {
                    (false, MenuAction::ShowAttachmentFile(vec![key]))
                }
                None => (true, MenuAction::Noop),
            };
            out.push(PopupMenuItem::Action {
                label: entry.label,
                icon: Some(entry.icon.to_owned()),
                shortcut: entry.hint,
                checked: false,
                danger: false,
                disabled,
                action,
            });
        }
        out
    }

    /// Show a Locate entry's address in the browser.
    pub fn open_link(&mut self, url: &str, cx: &mut Context<Self>) -> bool {
        let result = match &self.extra.url_open_hook {
            Some(hook) => hook(url),
            None => zn_ui_theme::platform::open_external_url_in_app(url, cx),
        };
        match result {
            Ok(()) => true,
            Err(error) => {
                self.toast("Could not open the link", Some(error), ToastKind::Error, cx);
                false
            }
        }
    }

    /// Resolve the display website hostname and optional cached PNG favicon path for an item's
    /// URL or DOI, triggering a non-blocking background pre-warm when enabled and not yet cached.
    pub fn item_header_favicon(
        &self,
        url: Option<&str>,
        doi: Option<&str>,
    ) -> (Option<String>, Option<std::path::PathBuf>) {
        let host = zn_http_fetch::favicon_cache::resolve_favicon_host(url, doi);
        #[cfg(not(target_arch = "wasm32"))]
        let cached = if self.card_fetch_site_icons {
            let existing = zn_http_fetch::favicon_cache::cached_favicon_path(url, doi);
            if existing.is_none() && host.is_some() {
                zn_http_fetch::favicon_cache::prewarm_favicon_for_url(url, doi, None);
            }
            existing
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let cached = None;
        (host, cached)
    }

    /// Whether [`Self::item_header_favicon`] will find no other icon for this item later.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn item_header_favicon_is_final(&self, url: Option<&str>, doi: Option<&str>) -> bool {
        zn_http_fetch::favicon_cache::fetch_is_over(url, doi)
    }

    pub fn locate_set_enabled(&mut self, index: usize, enabled: bool, cx: &mut Context<Self>) {
        if let Some(engine) = self.extra.locate_engines.get_mut(index) {
            engine.enabled = enabled;
            self.extra.save();
            cx.notify();
        }
    }

    pub fn locate_move(&mut self, index: usize, delta: isize, cx: &mut Context<Self>) {
        move_engine(&mut self.extra.locate_engines, index, delta);
        self.extra.save();
        cx.notify();
    }

    pub fn locate_remove(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.extra.locate_engines.len() {
            self.extra.locate_engines.remove(index);
            self.extra.save();
            cx.notify();
        }
    }

    pub fn locate_restore_defaults(&mut self, cx: &mut Context<Self>) {
        self.extra.locate_engines = default_engines();
        self.extra.save();
        self.toast("Default engines restored", None, ToastKind::Success, cx);
    }

    /// Add an engine from the address of its OpenSearch description (an XML file a search
    /// site publishes). An engine with the same name is replaced where it stands.
    pub fn locate_add_from_url(&mut self, url: &str, cx: &mut Context<Self>) {
        let url = url.trim().to_owned();
        let lower = url.to_ascii_lowercase();
        let http = lower.starts_with("http://") || lower.starts_with("https://");
        if !http || url.chars().any(char::is_whitespace) {
            self.toast("Enter an http(s) address", None, ToastKind::Error, cx);
            return;
        }
        if self.extra.locate_adding {
            return;
        }
        if let Some(hook) = self.extra.locate_fetch_hook.clone() {
            let fetched = hook(&url);
            self.finish_locate_add(&url, fetched, cx);
            return;
        }
        #[cfg(target_arch = "wasm32")]
        self.toast(
            "Adding engines is not available in the browser version",
            None,
            ToastKind::Info,
            cx,
        );
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.extra.locate_adding = true;
            cx.notify();
            let address = url.clone();
            let job = cx.background_executor().spawn(async move {
                use std::collections::BTreeMap;
                use zn_base::traits::{HttpBackend, HttpRequest};
                let fetch = move || -> Result<String, String> {
                    let response = zn_http_fetch::UreqHttpBackend::web()
                        .send(HttpRequest {
                            method: "GET".to_owned(),
                            url: address,
                            headers: BTreeMap::new(),
                            body: None,
                            timeout_ms: Some(15_000),
                        })
                        .map_err(|e| e.to_string())?;
                    if !(200..300).contains(&response.status) {
                        return Err(format!("The server answered {}", response.status));
                    }
                    Ok(String::from_utf8_lossy(&response.body).into_owned())
                };
                fetch()
            });
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let fetched = job.await;
                let _ = this.update(cx, |state, cx| state.finish_locate_add(&url, fetched, cx));
            })
            .detach();
        }
    }

    fn finish_locate_add(
        &mut self,
        url: &str,
        fetched: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        self.extra.locate_adding = false;
        let parsed = fetched.and_then(|text| parse_open_search(&text));
        match parsed {
            Ok(mut engine) => {
                // A relative icon address is relative to the description.
                if let Some(icon) = engine.icon_source_uri.clone() {
                    if !icon.contains(':') {
                        if let Some(base) = url.rsplit_once('/').map(|(head, _)| head) {
                            engine.icon_source_uri =
                                Some(format!("{base}/{}", icon.trim_start_matches('/')));
                        }
                    }
                }
                let name = engine.name.clone();
                upsert_engine(&mut self.extra.locate_engines, engine);
                self.extra.save();
                self.toast(
                    format!("Added {name}"),
                    Some("It is in the Locate menu now.".to_owned()),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(error) => self.toast(
                "Could not add that engine",
                Some(error),
                ToastKind::Error,
                cx,
            ),
        }
        cx.notify();
    }

    /// Read (never write) Zotero's `locate/engines.json` and merge its engines into the list.
    /// `data_dir` is Zotero's data folder; `None` uses the one Zinc is set to read.
    pub fn locate_import_from_zotero(&mut self, data_dir: Option<PathBuf>, cx: &mut Context<Self>) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = data_dir;
            self.toast(
                "Importing engines is not available in the browser version",
                None,
                ToastKind::Info,
                cx,
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let dir = data_dir.unwrap_or_else(|| {
                PathBuf::from(
                    super::zotero_local_sync::zotero_local_dir_in_use(Some(self.db_path.as_str()))
                        .0,
                )
            });
            let path = dir.join("locate").join("engines.json");
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(_) => {
                    self.toast(
                        "Could not import",
                        Some(format!("No Zotero engines found at {}", path.display())),
                        ToastKind::Error,
                        cx,
                    );
                    return;
                }
            };
            match parse_zotero_engines(&text) {
                Ok(imported) if imported.is_empty() => self.toast(
                    "Could not import",
                    Some("That file holds no usable engines".to_owned()),
                    ToastKind::Error,
                    cx,
                ),
                Ok(imported) => {
                    let (added, replaced) = merge_engines(&mut self.extra.locate_engines, imported);
                    self.extra.save();
                    self.toast(
                        "Imported from Zotero",
                        Some(format!("{added} added, {replaced} replaced.")),
                        ToastKind::Success,
                        cx,
                    );
                }
                Err(error) => self.toast("Could not import", Some(error), ToastKind::Error, cx),
            }
        }
    }

    // ------------------------------------------------------------------ actions

    pub(super) fn run_extra_action(
        &mut self,
        action: ExtraAction,
        previous: Option<OpenMenu>,
        cx: &mut Context<Self>,
    ) {
        match action {
            ExtraAction::AddToAiChat(keys) => {
                if self.ai_chat.enabled {
                    self.pending_chat_items.extend(keys);
                    cx.notify();
                }
            }
            ExtraAction::Enter(items) => {
                if let Some(mut menu) = previous {
                    let parent_index = find_submenu_parent_index(&menu, &items);
                    let width = menu.width;
                    if let Some(last) = menu.submenus.last_mut() {
                        last.highlight = Some(parent_index);
                    } else {
                        menu.highlight = Some(parent_index);
                    }
                    menu.submenus.push(OpenSubmenu {
                        parent_index,
                        width,
                        items,
                        highlight: None,
                    });
                    self.open_menu = Some(menu);
                    cx.notify();
                }
            }
            ExtraAction::Replace(items) => {
                if let Some(mut menu) = previous {
                    if menu.submenus.pop().is_none() {
                        menu.items = items;
                        menu.highlight = None;
                    }
                    self.open_menu = Some(menu);
                    cx.notify();
                }
            }
            ExtraAction::OpenItem(key) => self.open_item_best(&key, cx),
            ExtraAction::OpenUrl(url) => {
                self.open_link(&url, cx);
            }
            ExtraAction::OpenAttachment {
                key,
                title,
                parent_key,
            } => {
                self.open_attachment(&key, &title, &parent_key, cx);
            }
            ExtraAction::OpenInZinc {
                key,
                title,
                parent_key,
            } => {
                self.open_attachment_tab(&key, &title, &parent_key, cx);
            }
            ExtraAction::OpenInDefaultApp(key) => self.open_attachment_in_default_app(&key, cx),
            ExtraAction::TrashChild(key) => {
                self.extra.trashed_child = Some(key.clone());
                self.confirm_move_to_trash(vec![key], cx);
            }
            ExtraAction::AddToCollection { keys, collection } => {
                self.add_items_to_collection(&keys, &collection, cx);
            }
            ExtraAction::ShowInCollection(key) => {
                self.set_view(LibraryView::Collection(key), cx);
            }
            ExtraAction::MarkRead { keys, read } => {
                if self.set_keys_read(&keys, read) {
                    self.save_read_state_now();
                }
                self.toast(
                    format!(
                        "Marked {} {}",
                        plural(keys.len(), "item", "items"),
                        if read { "read" } else { "unread" }
                    ),
                    None,
                    ToastKind::Info,
                    cx,
                );
                cx.notify();
            }
            ExtraAction::SetInPublications { keys, publish } => {
                self.set_in_publications(&keys, publish, cx);
            }
            ExtraAction::CreateBibliography(keys) => {
                let n = keys.len();
                self.copy_citations(
                    CitationCopy {
                        keys,
                        bibliography: true,
                        toast_title: format!(
                            "Copied bibliography of {}",
                            plural(n, "item", "items")
                        ),
                        show_text: false,
                        start_drag: false,
                    },
                    cx,
                );
            }
            ExtraAction::ExportItems(keys) => {
                self.export_collection_key = None;
                if self.selected_keys != keys {
                    self.selected_keys = keys.clone();
                    self.primary_selected = keys.last().cloned();
                }
                self.open_dialog = Some(ActiveDialog::ExportLibrary {
                    scope: format!("selected:{}", keys.len()),
                });
                cx.notify();
            }
            ExtraAction::ShowReferences(key) => self.show_item_references(&key, cx),
            ExtraAction::AddNote(key) => {
                self.select_only(&key, cx);
                self.create_child_note(&key, cx);
            }
            ExtraAction::ShowAttachForm(key, form) => self.request_attach_form(key, form, cx),
            ExtraAction::MoveToStorage(keys) => {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let storage = self.attachment_storage();
                    match storage.dir {
                        Some(dir) => self.move_attachment_files(
                            keys,
                            storage.behavior == "copy",
                            Some(dir),
                            cx,
                        ),
                        None => self.toast(
                            "Choose a storage folder first",
                            Some("Files & Storage in Settings sets it.".to_owned()),
                            ToastKind::Info,
                            cx,
                        ),
                    }
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = keys;
                    self.toast(
                        "File actions are not available in the browser version",
                        None,
                        ToastKind::Info,
                        cx,
                    );
                }
            }
        }
    }

    /// "Show in My Publications" / "Remove from My Publications".
    pub fn set_in_publications(&mut self, keys: &[String], publish: bool, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let mut changed = 0usize;
        for key in keys {
            let mut patch = Map::new();
            patch.insert("inPublications".into(), Value::Bool(publish));
            if patch_item(&*self.db, key, &patch).is_ok() {
                changed += 1;
            }
        }
        self.services.acknowledge_db_self_write();
        self.reload_after_write(cx);
        self.toast(
            if publish {
                format!(
                    "Added {} to My Publications",
                    plural(changed, "item", "items")
                )
            } else {
                format!(
                    "Removed {} from My Publications",
                    plural(changed, "item", "items")
                )
            },
            None,
            ToastKind::Success,
            cx,
        );
    }

    /// "Open": the best file of the item (PDF, then EPUB, then a snapshot, then any file), else
    /// its linked address, else its web address or DOI.
    pub fn open_item_best(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(detail) = self.extra_detail(key) else {
            return;
        };
        let text = |field: &str| {
            detail
                .data
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let title = {
            let t = text("title");
            if t.trim().is_empty() {
                "(untitled)".to_owned()
            } else {
                t
            }
        };
        if text("itemType") == "attachment" {
            let parent = text("parentItem");
            let parent = if parent.is_empty() {
                key.to_owned()
            } else {
                parent
            };
            if text("linkMode") == "linked_url" {
                let url = text("url");
                if url.is_empty() {
                    self.toast("No attachment or link to open", None, ToastKind::Info, cx);
                } else {
                    self.open_link(&url, cx);
                }
            } else {
                self.open_attachment(key, &title, &parent, cx);
            }
            return;
        }
        let files: Vec<_> = detail
            .children
            .iter()
            .filter(|c| c.item_type == "attachment" && c.has_file)
            .collect();
        let rank = |content_type: Option<&str>| -> usize {
            let ct = content_type.unwrap_or("").to_ascii_lowercase();
            if ct.contains("pdf") {
                0
            } else if ct.contains("epub") {
                1
            } else if ct.contains("html") {
                2
            } else {
                3
            }
        };
        let best = files
            .iter()
            .min_by_key(|c| rank(c.content_type.as_deref()))
            .map(|c| c.key.clone());
        if let Some(att) = best {
            self.open_attachment(&att, &title, key, cx);
            return;
        }
        let linked = detail
            .children
            .iter()
            .find(|c| c.item_type == "attachment" && c.link_mode.as_deref() == Some("linked_url"))
            .map(|c| c.key.clone());
        if let Some(att) = linked {
            if let Some(url) = self
                .extra_detail(&att)
                .and_then(|d| d.data.get("url").and_then(Value::as_str).map(str::to_owned))
                .filter(|u| !u.is_empty())
            {
                self.open_link(&url, cx);
                return;
            }
        }
        let item = LocateItem::from_data(&detail.data);
        match crate::locate::view_online_url(&item) {
            Some(url) => {
                self.open_link(&url, cx);
            }
            None => self.toast("No attachment or link to open", None, ToastKind::Info, cx),
        }
    }

    /// "References…": open the item's PDF with the References tab of the reader showing.
    pub fn show_item_references(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(detail) = self.extra_detail(key) else {
            return;
        };
        let pdf = detail
            .children
            .iter()
            .find(|c| {
                c.item_type == "attachment"
                    && c.has_file
                    && c.content_type
                        .as_deref()
                        .is_some_and(|t| t.to_ascii_lowercase().contains("pdf"))
            })
            .map(|c| c.key.clone());
        let Some(att) = pdf else {
            self.toast(
                "No PDF to read references from",
                Some("Attach the paper's PDF first.".to_owned()),
                ToastKind::Info,
                cx,
            );
            return;
        };
        let title = detail
            .data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("(untitled)")
            .to_owned();
        self.extra.pending_reader_sidebar = Some((att.clone(), "references".to_owned()));
        self.open_attachment_tab(&att, &title, key, cx);
        cx.notify();
    }
}

/// A key that moves the highlight in an open popup menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuNav {
    Next,
    Previous,
    First,
    Last,
}

impl MenuNav {
    /// The navigation a key press asks for (arrows, Home and End; Tab moves like the arrows).
    pub fn from_key(ks: &Keystroke) -> Option<Self> {
        let m = &ks.modifiers;
        if m.control || m.platform || m.alt {
            return None;
        }
        match (ks.key.as_str(), m.shift) {
            ("down", false) | ("tab", false) => Some(Self::Next),
            ("up", false) | ("tab", true) => Some(Self::Previous),
            ("home", false) | ("pageup", false) => Some(Self::First),
            ("end", false) | ("pagedown", false) => Some(Self::Last),
            _ => None,
        }
    }
}

impl AppState {
    /// Make `key` the only selected item (the list's selection and the item pane follow).
    fn select_only(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.selected_keys.len() == 1 && self.primary_selected.as_deref() == Some(key) {
            return;
        }
        let Some(index) = self.items.iter().position(|i| i.key == key) else {
            return;
        };
        self.selected_keys = vec![key.to_owned()];
        self.primary_selected = Some(key.to_owned());
        self.focus_index = index;
        self.editing_field = None;
        self.editing_note_key = None;
        self.load_selected_detail_sync();
        self.sync_services_selection();
        cx.notify();
    }

    /// Ask the item pane to show an attach form for the item.
    fn request_attach_form(&mut self, key: String, form: AttachForm, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        self.select_only(&key, cx);
        self.pending_attach_form = Some((key, form));
        cx.notify();
    }

    /// Move the highlight of the deepest open popup menu (arrow keys, Home, End). The highlight
    /// skips dividers, headings and greyed-out entries, and wraps around. Returns whether a menu
    /// is open.
    pub fn menu_navigate(&mut self, nav: MenuNav, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.open_menu.as_mut() else {
            return false;
        };
        let (items, highlight) = menu.active_items_and_highlight_mut();
        let usable: Vec<usize> = items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| match item {
                PopupMenuItem::Action {
                    disabled: false, ..
                } => Some(i),
                _ => None,
            })
            .collect();
        let at = (*highlight).and_then(|h| usable.iter().position(|&i| i == h));
        let next = match (nav, at) {
            (_, _) if usable.is_empty() => None,
            (MenuNav::First, _) | (MenuNav::Next, None) => usable.first().copied(),
            (MenuNav::Last, _) | (MenuNav::Previous, None) => usable.last().copied(),
            (MenuNav::Next, Some(p)) => Some(usable[(p + 1) % usable.len()]),
            (MenuNav::Previous, Some(p)) => Some(usable[(p + usable.len() - 1) % usable.len()]),
        };
        if *highlight != next {
            *highlight = next;
            cx.notify();
        }
        true
    }

    /// Open (or switch) the cascading popout submenu hanging off entry `parent_index` of the
    /// menu at `depth` (`0` = root menu, `1+` = nested submenu). Closes any deeper submenus.
    pub fn open_menu_submenu(
        &mut self,
        depth: usize,
        parent_index: usize,
        items: Vec<PopupMenuItem>,
        highlight_first: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.open_menu.as_mut() else {
            return;
        };
        if depth > menu.submenus.len() {
            return;
        }
        if let Some(existing) = menu.submenus.get(depth) {
            if existing.parent_index == parent_index
                && menu.submenus.len() == depth + 1
                && (!highlight_first || existing.highlight.is_some())
            {
                return;
            }
        }
        menu.submenus.truncate(depth);
        if depth == 0 {
            menu.highlight = Some(parent_index);
        } else if let Some(parent) = menu.submenus.get_mut(depth - 1) {
            parent.highlight = Some(parent_index);
        }
        let initial_highlight = if highlight_first {
            items.iter().position(|it| {
                matches!(
                    it,
                    PopupMenuItem::Action {
                        disabled: false,
                        ..
                    }
                )
            })
        } else {
            None
        };
        let width = menu.width;
        menu.submenus.push(OpenSubmenu {
            parent_index,
            width,
            items,
            highlight: initial_highlight,
        });
        cx.notify();
    }

    /// Close all cascading popout submenus deeper than `depth` (`0` keeps only the root menu).
    pub fn close_submenus_after(&mut self, depth: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.open_menu.as_mut() {
            if menu.submenus.len() > depth {
                menu.submenus.truncate(depth);
                cx.notify();
            }
        }
    }

    /// Close the deepest open cascading submenu and return keyboard focus to its parent entry.
    pub fn pop_menu_submenu(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.open_menu.as_mut() else {
            return false;
        };
        let Some(popped) = menu.submenus.pop() else {
            return false;
        };
        if let Some(parent) = menu.submenus.last_mut() {
            parent.highlight = Some(popped.parent_index);
        } else {
            menu.highlight = Some(popped.parent_index);
        }
        cx.notify();
        true
    }

    /// Forget the keyboard highlight on the deepest active menu (the mouse took over).
    pub fn menu_clear_highlight(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.open_menu.as_mut() {
            let (_, highlight) = menu.active_items_and_highlight_mut();
            if highlight.take().is_some() {
                cx.notify();
            }
        }
    }

    /// The highlighted entry's label and action in the deepest active menu.
    pub fn menu_highlighted(&self) -> Option<(String, MenuAction)> {
        let menu = self.open_menu.as_ref()?;
        match menu.active_items().get(menu.active_highlight()?)? {
            PopupMenuItem::Action {
                label,
                action,
                disabled: false,
                ..
            } => Some((label.clone(), action.clone())),
            _ => None,
        }
    }

    /// The highlighted entry's `(depth, index, label, action)` in the deepest active menu.
    pub fn menu_highlighted_entry(&self) -> Option<(usize, usize, String, MenuAction)> {
        let menu = self.open_menu.as_ref()?;
        let depth = menu.active_depth();
        let idx = menu.active_highlight()?;
        match menu.active_items().get(idx)? {
            PopupMenuItem::Action {
                label,
                action,
                disabled: false,
                ..
            } => Some((depth, idx, label.clone(), action.clone())),
            _ => None,
        }
    }

    /// Whether a cascading submenu is currently open (can be popped with Left).
    pub fn has_open_submenu(&self) -> bool {
        self.open_menu
            .as_ref()
            .is_some_and(|m| !m.submenus.is_empty())
    }
}

fn find_submenu_parent_index(menu: &OpenMenu, target: &[PopupMenuItem]) -> usize {
    let items = menu.active_items();
    let matches_target = |candidate: &[PopupMenuItem]| -> bool {
        candidate.len() == target.len()
            && candidate
                .iter()
                .zip(target.iter())
                .all(|(a, b)| match (a, b) {
                    (
                        PopupMenuItem::Action { label: la, .. },
                        PopupMenuItem::Action { label: lb, .. },
                    ) => la == lb,
                    (PopupMenuItem::Heading(ha), PopupMenuItem::Heading(hb)) => ha == hb,
                    (PopupMenuItem::Separator, PopupMenuItem::Separator) => true,
                    _ => false,
                })
    };
    if let Some(hi) = menu.active_highlight() {
        if let Some(PopupMenuItem::Action {
            action: MenuAction::Extra(ExtraAction::Enter(cand)),
            ..
        }) = items.get(hi)
        {
            if matches_target(cand) {
                return hi;
            }
        }
    }
    items
        .iter()
        .position(|it| match it {
            PopupMenuItem::Action {
                action: MenuAction::Extra(ExtraAction::Enter(cand)),
                ..
            } => matches_target(cand),
            _ => false,
        })
        .unwrap_or(0)
}

/// What a key press meant at the window level (see [`AppState::handle_global_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalKey {
    /// Not a window-level shortcut: let the key go on.
    Ignored,
    /// A shortcut ran.
    Handled,
    /// The quick search box should take the keyboard (the window does that).
    FocusSearch,
}

impl AppState {
    /// The tabs of the top bar, left to right, in user order (including `ActiveTab::Library`).
    pub fn tab_order(&self) -> Vec<ActiveTab> {
        self.all_tabs_in_order()
    }

    /// Go `delta` tabs along, wrapping around (Ctrl+Tab and Ctrl+Shift+Tab).
    pub fn step_tab(&mut self, delta: isize, cx: &mut Context<Self>) {
        let order = self.tab_order();
        let at = order
            .iter()
            .position(|t| *t == self.active_tab)
            .unwrap_or(0) as isize;
        let next = (at + delta).rem_euclid(order.len() as isize) as usize;
        self.select_tab(order[next].clone(), cx);
    }

    /// The n-th tab (1 to 9); 9 is always the last tab, as in browsers and Zotero.
    pub fn go_to_tab(&mut self, n: usize, cx: &mut Context<Self>) {
        let order = self.tab_order();
        let index = if n >= 9 {
            order.len() - 1
        } else {
            n.saturating_sub(1)
        };
        if let Some(tab) = order.get(index).cloned() {
            self.select_tab(tab, cx);
        }
    }

    /// Close the tab on screen (Ctrl+W). The library tab and pinned tabs stay.
    pub fn close_active_tab(&mut self, cx: &mut Context<Self>) -> bool {
        if self.pinned_tabs.contains(&self.active_tab) {
            return false;
        }
        match self.active_tab.clone() {
            ActiveTab::Library => false,
            ActiveTab::Reader(id) => {
                self.close_reader_tab(&id, cx);
                true
            }
            ActiveTab::Note(id) => {
                self.close_note_tab(&id, cx);
                true
            }
            ActiveTab::NewTab(id) => {
                self.close_new_tab(&id, cx);
                true
            }
            ActiveTab::Settings => {
                self.close_settings(cx);
                true
            }
        }
    }

    /// [`Self::handle_global_key`] while the keys belong to a pane of their own, such as AI Chat:
    /// only switching, closing and reopening tabs and opening a new window.
    pub fn handle_tab_and_window_key(
        &mut self,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> GlobalKey {
        // Keys without a command of their own are the fixed tab and window keys, or nothing.
        let other_command = self
            .shortcuts
            .command_for(ks)
            .is_some_and(|c| !matches!(c.id, "tabs.next" | "tabs.previous" | "tabs.close"));
        if other_command {
            GlobalKey::Ignored
        } else {
            self.handle_global_key(ks, cx)
        }
    }

    /// Window-level shortcuts: tabs (Ctrl+Tab, Ctrl+T, Ctrl+W, Ctrl+1 to 9), the quick search box,
    /// and adding an item. Ignored while a menu or dialog is open.
    pub fn handle_global_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> GlobalKey {
        if self.open_dialog.is_some() || self.open_menu.is_some() {
            return GlobalKey::Ignored;
        }
        let m = &ks.modifiers;
        if (m.control || m.platform) && !m.alt && m.shift && !m.function {
            if ks.key.eq_ignore_ascii_case("t") {
                self.reopen_closed_tab(cx);
                return GlobalKey::Handled;
            }
        }
        if (m.control || m.platform) && m.alt && !m.shift && !m.function {
            if ks.key.eq_ignore_ascii_case("n") {
                self.request_new_window(cx);
                return GlobalKey::Handled;
            }
        }
        if (m.control || m.platform) && !m.alt && !m.shift && !m.function {
            if ks.key == ";" {
                self.open_tabs_switcher(cx);
                return GlobalKey::Handled;
            }
            if let Some(n) = ks.key.chars().next().and_then(|c| c.to_digit(10)) {
                if ks.key.len() == 1 && (1..=9).contains(&n) {
                    self.go_to_tab(n as usize, cx);
                    return GlobalKey::Handled;
                }
            }
        }
        let Some(command) = self.shortcuts.command_for(ks) else {
            return GlobalKey::Ignored;
        };
        let on_library = self.active_tab == ActiveTab::Library;
        match command.id {
            "tabs.next" => self.step_tab(1, cx),
            "tabs.previous" => self.step_tab(-1, cx),
            "tabs.new" => {
                self.open_new_tab(cx);
            }
            "tabs.close" => {
                if !self.close_active_tab(cx) {
                    return GlobalKey::Ignored;
                }
            }
            // Ctrl+F finds in a document; in the library it goes to the quick search box.
            "reader.find" if on_library => return GlobalKey::FocusSearch,
            "library.focus_search" => {
                if !on_library {
                    let tab = self.active_library_tab_id.clone();
                    self.activate_library_tab(tab.as_deref(), cx);
                }
                return GlobalKey::FocusSearch;
            }
            "library.new_item" => {
                self.run_menu_action(MenuAction::OpenNewItemDialog("journalArticle".into()), cx)
            }
            "library.add_by_identifier" => {
                self.run_menu_action(MenuAction::OpenAddByIdentifierDialog, cx)
            }
            "library.advanced_search" => {
                self.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx)
            }
            _ => return GlobalKey::Ignored,
        }
        GlobalKey::Handled
    }
}

/// The attachment "Show File" reveals: the best child file, else the item itself when it is
/// a stored attachment, else none.
fn locate_file_key(detail: &ItemDetail) -> Option<String> {
    let files: Vec<_> = detail.children.iter().filter(|c| c.has_file).collect();
    let best = files
        .iter()
        .find(|c| {
            c.content_type
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains("pdf"))
        })
        .or_else(|| files.first());
    if let Some(c) = best {
        return Some(c.key.clone());
    }
    let is_attachment = detail.data.get("itemType").and_then(Value::as_str) == Some("attachment");
    let linked_url = detail.data.get("linkMode").and_then(Value::as_str) == Some("linked_url");
    if is_attachment && !linked_url {
        return detail
            .data
            .get("key")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .map(str::to_owned);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_reads_numbers_by_value() {
        let mut names = vec!["Chapter 10", "chapter 2", "Chapter 1", "Appendix"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, ["Appendix", "Chapter 1", "chapter 2", "Chapter 10"]);
    }
}
