//! The menu of one attachment or note: a right-click on its row below an item in the list, and "More actions" on its
//! card in the item pane.

use std::path::Path;

use gpui::Context;
use serde_json::Value;
use zn_db::db::attachments::get_attachment_with_base;
use zn_db::db::items::{ChildSummary, ItemSummary, get_item_detail};
use zn_db::files::zotmoov::attachment_keys_of;
use zn_i18n::{Arg, MsgId};
use zn_ui_theme::{is_web_snapshot_content_type, tf, tr};

use super::AppState;
use super::menus_extra::ExtraAction;
use crate::attachment_kind::{AttachmentKind, classify_attachment};
use crate::types::{ActiveDialog, LibraryView, MenuAction, PdfOpenWith, PopupMenuItem, ToastKind};

pub const CHILD_MENU_W: f32 = 236.;

fn entry(label: impl Into<String>, icon: &str, disabled: bool, action: MenuAction) -> PopupMenuItem {
    PopupMenuItem::Action {
        label: label.into(),
        icon: Some(icon.to_owned()),
        shortcut: None,
        checked: false,
        danger: matches!(
            action,
            MenuAction::Extra(ExtraAction::TrashChild(_))
                | MenuAction::MoveItemsToTrash(_)
                | MenuAction::ConfirmDeletePermanently(_)
        ),
        disabled,
        action,
    }
}

impl AppState {
    /// The entries for `child`, an attachment or a note of `parent_key`. `tab_title` names the tab that "Open" opens,
    /// and `trash` is what "Move to Trash" does.
    pub fn child_menu(
        &self,
        parent_key: &str,
        tab_title: &str,
        child: &ChildSummary,
        trash: MenuAction,
    ) -> Vec<PopupMenuItem> {
        let in_trash = self.view == LibraryView::Trash;
        let read_only = self.is_active_library_readonly();
        let mut menu = Vec::new();
        if child.item_type == "attachment" {
            let (path, url) = self.resolve_attachment_path_and_url(&child.key);
            if child.link_mode.as_deref() == Some("linked_url") {
                let open = url.filter(|url| !url.trim().is_empty()).map_or(MenuAction::Noop, |url| MenuAction::Extra(ExtraAction::OpenUrl(url)));
                menu.push(entry(tr(MsgId::ItemMenuOpen), "external-link", matches!(open, MenuAction::Noop), open));
                self.push_copy_link(&mut menu, &child.key, in_trash);
                if !in_trash {
                    menu.push(PopupMenuItem::Separator);
                    self.push_edit_title(&mut menu, &child.key);
                }
            } else {
                self.push_file_entries(&mut menu, parent_key, tab_title, child, path.as_deref(), in_trash);
            }
            menu.push(PopupMenuItem::Separator);
        } else {
            self.push_copy_link(&mut menu, &child.key, in_trash);
        }
        menu.push(if in_trash {
            entry(tr(MsgId::ItemMenuDeletePermanently), "trash-2", read_only, MenuAction::ConfirmDeletePermanently(vec![child.key.clone()]))
        } else {
            entry(tr(MsgId::ItemMenuMoveToTrash), "trash-2", read_only, trash)
        });
        menu
    }

    /// The browser version does not open `zinc://` links, and a link into the Trash leads nowhere.
    fn push_copy_link(&self, menu: &mut Vec<PopupMenuItem>, key: &str, in_trash: bool) {
        if !cfg!(target_arch = "wasm32") && !in_trash {
            menu.push(entry(tr(MsgId::ItemMenuCopyLink), "link", false, MenuAction::CopyLinks(vec![key.to_owned()])));
        }
    }

    fn push_file_entries(
        &self,
        menu: &mut Vec<PopupMenuItem>,
        parent_key: &str,
        tab_title: &str,
        child: &ChildSummary,
        path: Option<&str>,
        in_trash: bool,
    ) {
        // The browser version keeps its files in a folder that only Zinc can read, and cannot rename or move them.
        let desktop = !cfg!(target_arch = "wasm32");
        let on_disk = path.is_some_and(|path| !desktop || Path::new(path).exists());
        let is_page = is_web_snapshot_content_type(child.content_type.as_deref().unwrap_or(""));
        // A saved web page without its file opens at its address.
        menu.push(entry(
            tr(MsgId::ItemMenuOpen),
            if is_page { "globe" } else { "book-open" },
            !on_disk && !self.opens_without_file(&child.key, parent_key),
            MenuAction::Extra(ExtraAction::OpenAttachment {
                key: child.key.clone(),
                title: tab_title.to_owned(),
                parent_key: parent_key.to_owned(),
            }),
        ));
        let keys = vec![child.key.clone()];
        let elsewhere = self.opens_pdfs_elsewhere()
            && classify_attachment(child.content_type.as_deref().unwrap_or(""), path) == AttachmentKind::Pdf;
        if elsewhere {
            menu.push(entry(
                tr(MsgId::ItemMenuOpenInZinc),
                "book-open",
                !on_disk,
                MenuAction::Extra(ExtraAction::OpenInZinc {
                    key: child.key.clone(),
                    title: tab_title.to_owned(),
                    parent_key: parent_key.to_owned(),
                }),
            ));
        }
        // "Open" does the same then.
        let is_default = elsewhere && self.pdf_open_with == PdfOpenWith::System;
        if desktop && !is_default {
            menu.push(entry(
                tr(MsgId::ItemMenuOpenInDefaultApp),
                "external-link",
                !on_disk,
                MenuAction::Extra(ExtraAction::OpenInDefaultApp(child.key.clone())),
            ));
        }
        if desktop {
            menu.push(entry(
                tf(
                    MsgId::ItemMenuShowInFileManager,
                    &[("manager", Arg::Ltr(zn_ui_theme::platform::file_manager_name()))],
                ),
                "folder-open",
                !on_disk,
                MenuAction::ShowAttachmentFile(keys.clone()),
            ));
        }
        self.push_copy_link(menu, &child.key, in_trash);
        if in_trash {
            return;
        }
        menu.push(PopupMenuItem::Separator);
        self.push_edit_title(menu, &child.key);
        if desktop {
            let disabled = !on_disk || !self.can_change_file(&child.key);
            menu.push(entry(
                tr(MsgId::ItemMenuRenameFile),
                "edit",
                disabled,
                MenuAction::RenameAttachmentFile(keys.clone()),
            ));
            menu.push(entry(
                tr(MsgId::ItemMenuRenameFromMetadata),
                "file-pen",
                disabled,
                MenuAction::RenameAttachmentFromMetadata(keys.clone()),
            ));
            if child.link_mode.as_deref() == Some("linked_file") {
                menu.push(entry(tr(MsgId::ItemMenuMoveIntoZinc), "file-input", disabled, MenuAction::ConvertAttachmentToStored(keys)));
            }
        }
    }

    fn push_edit_title(&self, menu: &mut Vec<PopupMenuItem>, key: &str) {
        let read_only = self.is_active_library_readonly();
        menu.push(entry(
            tr(MsgId::ItemMenuEditTitle),
            "type",
            read_only,
            MenuAction::EditAttachmentTitle(key.to_owned()),
        ));
    }

    pub(super) fn open_attachment_title_dialog(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let detail = get_item_detail(&*self.db, &key).ok().flatten();
        let title = detail.as_ref().and_then(|detail| detail.data.get("title")).and_then(Value::as_str);
        let current_title = title.unwrap_or_default().to_owned();
        self.open_dialog = Some(ActiveDialog::EditAttachmentTitle { key, current_title });
        cx.notify();
    }

    /// Saves the title of an attachment. Without one, it gets the name of its file or its address, like a new one.
    pub fn save_attachment_title(&mut self, key: &str, title: &str, cx: &mut Context<Self>) {
        let mut title = title.trim().to_owned();
        if title.is_empty() {
            let detail = get_item_detail(&*self.db, key).ok().flatten();
            let stored = detail.as_ref().and_then(|d| d.data.get("filename")).and_then(Value::as_str);
            let (path, url) = self.resolve_attachment_path_and_url(key);
            // Without the folder for linked files, Zinc has no path. The name is the same in any folder.
            let path = path.or_else(|| get_attachment_with_base(&*self.db, key, Some("/")).ok()??.path);
            // The path of a file that is not on this computer can still have a prefix.
            let from_path = path.as_deref().and_then(|path| {
                Path::new(path.strip_prefix("storage:").unwrap_or(path)).file_name()?.to_str()
            });
            let Some(name) = stored.filter(|name| !name.is_empty()).or(from_path).or(url.as_deref()) else {
                return;
            };
            title = name.to_owned();
        }
        self.patch_item_field(key, "title", Value::String(title), cx);
    }

    /// Whether Zinc can rename or move the file of an attachment. It leaves the files of groups alone, and those that it
    /// finds in its storage folder although the library names no file.
    fn can_change_file(&self, key: &str) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = key;
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            !self.is_active_library_readonly()
                && super::attachment_files::attachment_files_writable(self.attachment_library_id(key))
                && self.attachment_current_path(&[key.to_owned()]).is_some()
        }
    }

    /// The entries that rename the main file of `item`, or of all the papers in `keys` when several are selected. Only
    /// their metadata can name several files. A file that is itself in the list is not called the main one.
    pub fn rename_file_entries(&self, item: &ItemSummary, keys: &[String]) -> Vec<PopupMenuItem> {
        if keys.len() > 1 {
            let action = MenuAction::RenameAttachmentFromMetadata(keys.to_vec());
            return vec![entry(tr(MsgId::ItemMenuRenameMainFilesFromMetadata), "file-pen", false, action)];
        }
        let (by_name, from_metadata) = if item.item_type == "attachment" {
            (MsgId::ItemMenuRenameFile, MsgId::ItemMenuRenameFromMetadata)
        } else {
            (MsgId::ItemMenuRenameMainFile, MsgId::ItemMenuRenameMainFileFromMetadata)
        };
        let Some(file) = self.file_to_rename(&item.key) else {
            return Vec::new();
        };
        let on_disk = self.resolve_attachment_path(&file).is_some_and(|path| Path::new(&path).exists());
        let disabled = !on_disk || !self.can_change_file(&file);
        vec![
            entry(tr(by_name), "edit", disabled, MenuAction::RenameAttachmentFile(vec![file.clone()])),
            entry(tr(from_metadata), "file-pen", disabled, MenuAction::RenameAttachmentFromMetadata(vec![file])),
        ]
    }

    /// The main file of the item `key`. An item without one, such as a paper with a Word file, needs to have only one
    /// file. An attachment is its own file.
    pub(super) fn file_to_rename(&self, key: &str) -> Option<String> {
        self.main_file_of(key).or_else(|| self.only_file_of(key))
    }

    fn only_file_of(&self, key: &str) -> Option<String> {
        let mut files = attachment_keys_of(&*self.db, &[key.to_owned()]).unwrap_or_default();
        files.retain(|key| {
            get_attachment_with_base(&*self.db, key, None)
                .is_ok_and(|found| found.is_some_and(|found| found.link_mode != "linked_url"))
        });
        files.pop().filter(|_| files.is_empty())
    }

    /// "Open in Zinc" and "Open in Default App" of `item`, for the file that its "Open PDF" opens.
    pub fn item_open_with_entries(&self, item: &ItemSummary) -> Vec<PopupMenuItem> {
        let Some(main) = item.primary_attachment.as_ref() else {
            return Vec::new();
        };
        let key = self.main_file_to_open(item).unwrap_or_else(|| main.key.clone());
        let path = self.resolve_attachment_path(&key);
        let on_disk = path.as_deref().is_some_and(|path| Path::new(path).exists());
        let elsewhere = self.opens_pdfs_elsewhere()
            && classify_attachment(&main.content_type, path.as_deref()) == AttachmentKind::Pdf;
        let mut entries = Vec::new();
        if elsewhere {
            let title = item.title.clone();
            let action = ExtraAction::OpenInZinc { key: key.clone(), title, parent_key: item.key.clone() };
            entries.push(entry(tr(MsgId::ItemMenuOpenInZinc), "book-open", !on_disk, MenuAction::Extra(action)));
        }
        if !cfg!(target_arch = "wasm32") && !(elsewhere && self.pdf_open_with == PdfOpenWith::System) {
            let action = MenuAction::Extra(ExtraAction::OpenInDefaultApp(key));
            entries.push(entry(tr(MsgId::ItemMenuOpenInDefaultApp), "external-link", !on_disk, action));
        }
        entries
    }

    /// Open `child`, an attachment of `parent_key`: a web link in the browser, a file in a tab or in its default app.
    pub fn open_child(&mut self, parent_key: &str, tab_title: &str, child: &ChildSummary, cx: &mut Context<Self>) {
        if child.link_mode.as_deref() != Some("linked_url") {
            self.open_attachment(&child.key, tab_title, parent_key, cx);
        } else if let Some(url) =
            self.resolve_attachment_path_and_url(&child.key).1.filter(|url| !url.trim().is_empty())
        {
            self.open_link(&url, cx);
        } else {
            self.toast(tr(MsgId::StateNoAttachmentToOpen), None, ToastKind::Info, cx);
        }
    }

    pub(super) fn open_attachment_in_default_app(&mut self, key: &str, cx: &mut Context<Self>) {
        match self.resolve_attachment_path_and_url(key).0 {
            Some(path) if Path::new(&path).exists() => {
                self.confirm_or_open_external_attachment(Path::new(&path), Some(key), cx);
            }
            _ => self.toast(zn_i18n::t(zn_i18n::MsgId::ToastAttachmentNoLocalFile).to_string(), None, ToastKind::Info, cx),
        }
    }
}
