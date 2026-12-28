//! The menu of one attachment or note: a right-click on its row below an item in the list, and "More actions" on its
//! card in the item pane.

use std::path::Path;

use gpui::Context;
use zn_db::db::items::ChildSummary;
use zn_ui_theme::is_web_snapshot_content_type;

use super::AppState;
use super::menus_extra::ExtraAction;
use crate::types::{LibraryView, MenuAction, PopupMenuItem, ToastKind};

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
                menu.push(entry("Open", "external-link", matches!(open, MenuAction::Noop), open));
            } else {
                self.push_file_entries(&mut menu, parent_key, tab_title, child, path.as_deref(), in_trash);
            }
            menu.push(PopupMenuItem::Separator);
        }
        menu.push(if in_trash {
            entry("Delete Permanently…", "trash-2", read_only, MenuAction::ConfirmDeletePermanently(vec![child.key.clone()]))
        } else {
            entry("Move to Trash", "trash-2", read_only, trash)
        });
        menu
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
            "Open",
            if is_page { "globe" } else { "book-open" },
            !on_disk && !self.opens_without_file(&child.key, parent_key),
            MenuAction::Extra(ExtraAction::OpenAttachment {
                key: child.key.clone(),
                title: tab_title.to_owned(),
                parent_key: parent_key.to_owned(),
            }),
        ));
        let keys = vec![child.key.clone()];
        if desktop {
            menu.push(entry(
                "Open in Default App",
                "external-link",
                !on_disk,
                MenuAction::Extra(ExtraAction::OpenInDefaultApp(child.key.clone())),
            ));
            menu.push(entry(
                format!("Show in {}", zn_ui_theme::platform::file_manager_name()),
                "folder-open",
                !on_disk,
                MenuAction::ShowAttachmentFile(keys.clone()),
            ));
        }
        if desktop && !in_trash {
            let disabled = !on_disk || !self.can_change_file(&child.key);
            menu.push(PopupMenuItem::Separator);
            menu.push(entry(
                "Rename File…",
                "edit",
                disabled,
                MenuAction::RenameAttachmentFile(keys.clone()),
            ));
            menu.push(entry(
                "Rename from Metadata",
                "file-pen",
                disabled,
                MenuAction::RenameAttachmentFromMetadata(keys.clone()),
            ));
            if child.link_mode.as_deref() == Some("linked_file") {
                menu.push(entry("Move into Zinc", "file-input", disabled, MenuAction::ConvertAttachmentToStored(keys)));
            }
        }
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

    /// Open `child`, an attachment of `parent_key`: a web link in the browser, a file in a tab or in its default app.
    pub fn open_child(&mut self, parent_key: &str, tab_title: &str, child: &ChildSummary, cx: &mut Context<Self>) {
        if child.link_mode.as_deref() != Some("linked_url") {
            self.open_attachment_tab(&child.key, tab_title, parent_key, cx);
        } else if let Some(url) =
            self.resolve_attachment_path_and_url(&child.key).1.filter(|url| !url.trim().is_empty())
        {
            self.open_link(&url, cx);
        } else {
            self.toast("No attachment or link to open", None, ToastKind::Info, cx);
        }
    }

    pub(super) fn open_attachment_in_default_app(&mut self, key: &str, cx: &mut Context<Self>) {
        match self.resolve_attachment_path_and_url(key).0 {
            Some(path) if Path::new(&path).exists() => {
                self.confirm_or_open_external_attachment(Path::new(&path), Some(key), cx);
            }
            _ => self.toast("This attachment has no file on this computer", None, ToastKind::Info, cx),
        }
    }
}
