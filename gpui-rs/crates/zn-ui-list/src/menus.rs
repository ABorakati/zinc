use zn_ui_state::{
    AppState, GroupBy, ItemSummary, LibraryView, MenuAction, PopupMenuItem, QuickSearchMode,
    SortLevel,
};

use crate::groups::{field_str, is_regular, is_starred, open_label};

pub const SORT_OPTION_KEYS: &[&str] = &[
    "title",
    "creator",
    "year",
    "dateAdded",
    "dateModified",
    "itemType",
    "publication",
    "publisher",
    "language",
    "attachmentCount",
    "noteCount",
    "citationKey",
    "DOI",
];

/// Complete 15-column Zotero set for the Classic Table column picker.
pub const TABLE_PICKER_COLUMNS: &[(&str, &str)] = &[
    ("title", "Title"),
    ("creator", "Creator"),
    ("year", "Year"),
    ("publication", "Publication"),
    ("itemType", "Item Type"),
    ("citationKey", "Citation Key"),
    ("DOI", "DOI"),
    ("tags", "Tags"),
    ("publisher", "Publisher"),
    ("language", "Language"),
    ("extra", "Extra"),
    ("dateAdded", "Date Added"),
    ("dateModified", "Date Modified"),
    ("attachmentCount", "Attachments"),
    ("noteCount", "Notes"),
];

/// Normalize legacy column aliases stored in `AppState::visible_columns` to canonical column IDs.
pub fn canonical_column_id(id: &str) -> &str {
    match id {
        "publicationTitle" => "publication",
        "attachments" => "attachmentCount",
        "notes" => "noteCount",
        other => other,
    }
}

pub fn column_label(id: &str) -> &'static str {
    let canon = canonical_column_id(id);
    for &(k, lbl) in TABLE_PICKER_COLUMNS {
        if k == canon {
            return lbl;
        }
    }
    SortLevel::key_label(canon)
}

fn action_item(
    label: impl Into<String>,
    icon: Option<&str>,
    shortcut: Option<&str>,
    checked: bool,
    danger: bool,
    disabled: bool,
    action: MenuAction,
) -> PopupMenuItem {
    PopupMenuItem::Action {
        label: label.into(),
        icon: icon.map(str::to_owned),
        shortcut: shortcut.map(str::to_owned),
        checked,
        danger,
        disabled,
        action,
    }
}

pub fn quick_search_mode_menu(current: QuickSearchMode) -> Vec<PopupMenuItem> {
    QuickSearchMode::ALL
        .iter()
        .map(|&m| {
            action_item(
                m.label(),
                None,
                None,
                m == current,
                false,
                false,
                MenuAction::SetQuickSearchMode(m),
            )
        })
        .collect()
}

pub fn is_plugin_enabled(st: &AppState, plugin_id: &str) -> bool {
    !st.plugins
        .plugins
        .iter()
        .any(|p| p.id == plugin_id && !p.enabled)
}

pub fn tools_menu(st: &AppState) -> Vec<PopupMenuItem> {
    let mut out = vec![
        action_item(
            "Import file (BibTeX, RIS, Zotero, Mendeley)…",
            Some("file-input"),
            None,
            false,
            false,
            false,
            MenuAction::OpenImportDialog,
        ),
        action_item(
            "Export library…",
            Some("file-output"),
            None,
            false,
            false,
            false,
            MenuAction::OpenExportDialog,
        ),
        PopupMenuItem::Separator,
        action_item(
            "Empty Trash…",
            Some("trash-2"),
            None,
            false,
            false,
            false,
            MenuAction::ConfirmEmptyTrash,
        ),
        action_item(
            "Delete Automatic Tags in This Library…",
            Some("tags"),
            None,
            false,
            false,
            false,
            MenuAction::ConfirmDeleteAutomaticTags,
        ),
        PopupMenuItem::Separator,
        action_item(
            "Advanced Search…",
            Some("search"),
            Some("Ctrl+Shift+F"),
            false,
            false,
            false,
            MenuAction::OpenSavedSearchBuilder,
        ),
        action_item(
            "Duplicate Items",
            Some("git-merge"),
            None,
            false,
            false,
            false,
            MenuAction::OpenDuplicateMerge,
        ),
        action_item(
            "Manage Plugins…",
            Some("puzzle"),
            None,
            false,
            false,
            false,
            MenuAction::OpenPluginManager,
        ),
        PopupMenuItem::Separator,
        action_item(
            "Rebuild Search Index",
            Some("refresh-cw"),
            None,
            false,
            false,
            false,
            MenuAction::RebuildSearchIndex,
        ),
        #[cfg(not(target_arch = "wasm32"))]
        action_item(
            "Index Missing Files",
            Some("file-search"),
            None,
            false,
            false,
            false,
            MenuAction::IndexMissingFiles,
        ),
        action_item(
            "Customize Cards",
            Some("sliders-horizontal"),
            None,
            false,
            false,
            false,
            MenuAction::OpenSettingsSection("appearance".into()),
        ),
    ];

    let plugin_tools: Vec<_> = st
        .plugins
        .menus
        .iter()
        .filter(|m| m.location == "tools" && is_plugin_enabled(st, &m.plugin_id))
        .collect();
    if !plugin_tools.is_empty() {
        out.push(PopupMenuItem::Separator);
        out.push(PopupMenuItem::Heading("Plugins".into()));
        for entry in plugin_tools {
            out.push(action_item(
                entry.label.clone(),
                entry.icon.as_deref().or(Some("puzzle")),
                None,
                false,
                false,
                false,
                MenuAction::RunPluginAction {
                    plugin_id: entry.plugin_id.clone(),
                    action_id: entry.id.clone(),
                },
            ));
        }
    }

    out.push(PopupMenuItem::Separator);
    out.push(action_item(
        "Settings…",
        Some("settings"),
        Some("Ctrl+,"),
        false,
        false,
        false,
        MenuAction::OpenSettingsSection("general".into()),
    ));
    out
}

pub fn add_menu() -> Vec<PopupMenuItem> {
    vec![
        action_item(
            "Add by Identifier (DOI/ISBN)…",
            Some("wand-sparkles"),
            None,
            false,
            false,
            false,
            MenuAction::OpenAddByIdentifierDialog,
        ),
        PopupMenuItem::Separator,
        PopupMenuItem::Heading("New Item".into()),
        action_item(
            "New Journal Article",
            Some("file-text"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("journalArticle".into()),
        ),
        action_item(
            "New Book",
            Some("book"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("book".into()),
        ),
        action_item(
            "New Conference Paper",
            Some("presentation"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("conferencePaper".into()),
        ),
        action_item(
            "New Preprint",
            Some("file-clock"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("preprint".into()),
        ),
        action_item(
            "New Web Page",
            Some("globe"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("webpage".into()),
        ),
        PopupMenuItem::Separator,
        action_item(
            "New Collection…",
            Some("folder-plus"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewCollectionDialog(None),
        ),
    ]
}

pub fn group_by_menu(current: GroupBy) -> Vec<PopupMenuItem> {
    let mut out = vec![PopupMenuItem::Heading("Group by".into())];
    for &g in GroupBy::ALL {
        out.push(action_item(
            g.label(),
            None,
            None,
            g == current,
            false,
            false,
            MenuAction::SetGroupBy(g),
        ));
    }
    out
}

pub fn sort_level_menu(index: usize, current_key: &str, removable: bool) -> Vec<PopupMenuItem> {
    let mut out = vec![PopupMenuItem::Heading(format!(
        "Sort level {} by",
        index + 1
    ))];
    for &k in SORT_OPTION_KEYS {
        let dir = SortLevel::default_dir_for(k);
        out.push(action_item(
            SortLevel::key_label(k),
            None,
            None,
            k == current_key,
            false,
            false,
            MenuAction::SetSortLevel {
                index,
                key: k.to_owned(),
                dir,
            },
        ));
    }
    if removable {
        out.push(PopupMenuItem::Separator);
        out.push(action_item(
            "Remove level",
            Some("trash-2"),
            None,
            false,
            true,
            false,
            MenuAction::RemoveSortLevel { index },
        ));
    }
    out
}

pub fn add_sort_level_menu(existing: &[SortLevel]) -> Vec<PopupMenuItem> {
    let mut out = vec![PopupMenuItem::Heading("Then sort by".into())];
    for &k in SORT_OPTION_KEYS {
        if existing.iter().any(|l| l.key == k) {
            continue;
        }
        out.push(action_item(
            SortLevel::key_label(k),
            None,
            None,
            false,
            false,
            false,
            MenuAction::AddSortLevel { key: k.to_owned() },
        ));
    }
    out
}

pub fn item_context_menu(st: &AppState, item: &ItemSummary) -> Vec<PopupMenuItem> {
    let in_trash = st.view == LibraryView::Trash;
    let keys = if st.is_selected(&item.key) && st.selected_keys.len() > 1 {
        st.selected_keys.clone()
    } else {
        vec![item.key.clone()]
    };
    let starred = is_starred(item);
    let mut out = Vec::new();

    if !in_trash && item.item_type == "attachment" && st.is_retrievable_pdf_attachment(&item.key) {
        let pdf_keys: Vec<String> = keys
            .iter()
            .filter(|k| st.is_retrievable_pdf_attachment(k))
            .cloned()
            .collect();
        if !pdf_keys.is_empty() {
            out.push(action_item(
                "Retrieve Metadata for PDF",
                Some("wand-sparkles"),
                None,
                false,
                false,
                false,
                MenuAction::RetrieveMetadataForPdf(pdf_keys),
            ));
            out.push(PopupMenuItem::Separator);
        }
    }

    if let Some(ref pa) = item.primary_attachment {
        out.push(action_item(
            open_label(&pa.content_type),
            Some("file-text"),
            None,
            false,
            false,
            false,
            MenuAction::OpenItemPrimary(item.key.clone()),
        ));
    }
    // Open (an item with no file), Locate and References…, as the old app's menu opened.
    out.extend(st.item_menu_open_entries(item, &keys));
    out.push(PopupMenuItem::Separator);

    out.push(action_item(
        "Copy Citation",
        Some("copy"),
        Some("Ctrl+Shift+C"),
        false,
        false,
        false,
        MenuAction::CopyCitation(item.key.clone()),
    ));
    out.push(action_item(
        "Copy Bibliography",
        Some("quote"),
        Some("Ctrl+Shift+A"),
        false,
        false,
        false,
        MenuAction::CopyBibliography(item.key.clone()),
    ));
    out.push(action_item(
        "Drag / Quick Copy Citation",
        Some("clipboard-copy"),
        Some("Shift+Drag"),
        false,
        false,
        false,
        MenuAction::CopyBibliography(item.key.clone()),
    ));

    if let Some(doi) = field_str(item, "DOI") {
        out.push(action_item(
            "Copy DOI",
            Some("link"),
            None,
            false,
            false,
            false,
            MenuAction::CopyDoi(doi),
        ));
    }

    // Mark as Read / Unread, the collections, My Publications, then Create Bibliography,
    // Export and Move to Storage Folder.
    out.push(PopupMenuItem::Separator);
    out.extend(st.item_menu_organize_entries(item, &keys));
    out.push(PopupMenuItem::Separator);
    out.extend(st.item_menu_output_entries(item, &keys));

    if is_regular(item) {
        out.push(PopupMenuItem::Separator);
        out.push(action_item(
            "Find full text",
            Some("download"),
            None,
            false,
            false,
            false,
            MenuAction::FindFullText(item.key.clone()),
        ));
        #[cfg(not(target_arch = "wasm32"))]
        if !in_trash && st.can_find_pdf_via_library(&item.key) {
            out.push(action_item(
                "Find PDF via library sign-in",
                Some("shield"),
                None,
                false,
                false,
                false,
                MenuAction::FindPdfViaLibrary(item.key.clone()),
            ));
        }
        out.push(action_item(
            "Pin Better BibTeX Citekey",
            Some("pin"),
            None,
            false,
            false,
            false,
            MenuAction::PinCitekey(item.key.clone()),
        ));
        out.push(action_item(
            "Copy Citation Key",
            Some("key-round"),
            None,
            false,
            false,
            false,
            MenuAction::CopyCitationKeys(keys.clone()),
        ));
        out.push(action_item(
            "Refresh Citation Key",
            Some("refresh-cw"),
            None,
            false,
            false,
            false,
            MenuAction::RefreshCitationKeys(keys.clone()),
        ));
    }

    if !in_trash {
        out.push(PopupMenuItem::Separator);
        // Duplicate Item copies top-level items; Create Parent Item is for a standalone attachment or note.
        out.push(action_item(
            if keys.len() > 1 {
                "Duplicate Items"
            } else {
                "Duplicate Item"
            },
            Some("copy"),
            None,
            false,
            false,
            false,
            MenuAction::DuplicateItems(keys.clone()),
        ));
        if keys.len() == 1 && matches!(item.item_type.as_str(), "attachment" | "note") {
            out.push(action_item(
                "Create Parent Item…",
                Some("corner-left-up"),
                None,
                false,
                false,
                false,
                MenuAction::OpenCreateParentDialog(item.key.clone()),
            ));
        }
        out.push(PopupMenuItem::Separator);
        out.push(action_item(
            "Rename File from Parent Metadata",
            Some("file-pen"),
            None,
            false,
            false,
            false,
            MenuAction::RenameAttachmentFromMetadata(keys.clone()),
        ));
        out.push(action_item(
            "Rename File…",
            Some("edit"),
            None,
            false,
            false,
            false,
            MenuAction::RenameAttachmentFile(keys.clone()),
        ));
        out.push(action_item(
            "Show File",
            Some("folder-open"),
            None,
            false,
            false,
            false,
            MenuAction::ShowAttachmentFile(keys.clone()),
        ));
        out.push(action_item(
            "Move Files to Folder…",
            Some("folder-open"),
            None,
            false,
            false,
            false,
            MenuAction::MoveAttachmentFiles {
                keys: keys.clone(),
                copy: false,
            },
        ));
        out.push(action_item(
            "Copy Files to Folder…",
            Some("copy"),
            None,
            false,
            false,
            false,
            MenuAction::MoveAttachmentFiles {
                keys: keys.clone(),
                copy: true,
            },
        ));
        out.push(action_item(
            "Convert Linked Files to Stored Files",
            Some("file-input"),
            None,
            false,
            false,
            false,
            MenuAction::ConvertAttachmentToStored(keys.clone()),
        ));
        out.push(action_item(
            "Attach Newest File from Folder",
            Some("download"),
            None,
            false,
            false,
            false,
            MenuAction::AttachNewestFile(keys.clone()),
        ));
        let merge_keys: Vec<String> = keys
            .iter()
            .filter(|k| st.items.iter().any(|i| &i.key == *k && is_regular(i)))
            .cloned()
            .collect();
        if merge_keys.len() > 1 {
            out.push(action_item(
                "Merge Items…",
                Some("git-merge"),
                None,
                false,
                false,
                false,
                MenuAction::OpenMergeItems(merge_keys),
            ));
        }
    }

    out.push(PopupMenuItem::Separator);
    out.push(action_item(
        if starred { "Remove Star" } else { "Star Item" },
        Some("star"),
        None,
        starred,
        false,
        false,
        MenuAction::ToggleStar(item.key.clone()),
    ));

    let plugin_items: Vec<_> = st
        .plugins
        .menus
        .iter()
        .filter(|m| m.location == "item" && is_plugin_enabled(st, &m.plugin_id))
        .collect();
    if !plugin_items.is_empty() {
        out.push(PopupMenuItem::Separator);
        for entry in plugin_items {
            out.push(action_item(
                entry.label.clone(),
                entry.icon.as_deref().or(Some("puzzle")),
                None,
                false,
                false,
                false,
                MenuAction::RunPluginAction {
                    plugin_id: entry.plugin_id.clone(),
                    action_id: entry.id.clone(),
                },
            ));
        }
    }

    out.push(PopupMenuItem::Separator);
    if in_trash {
        out.push(action_item(
            if keys.len() > 1 {
                format!("Restore {} Items", keys.len())
            } else {
                "Restore from Trash".into()
            },
            Some("rotate-ccw"),
            Some("Del"),
            false,
            false,
            false,
            MenuAction::RestoreItems(keys.clone()),
        ));
        // In the Trash the Delete key deletes for good, so the menu offers the same thing.
        out.push(action_item(
            if keys.len() > 1 {
                format!("Delete {} Items Permanently…", keys.len())
            } else {
                "Delete Permanently…".into()
            },
            Some("trash-2"),
            None,
            false,
            true,
            false,
            MenuAction::ConfirmDeletePermanently(keys),
        ));
    } else {
        out.push(action_item(
            if keys.len() > 1 {
                format!("Move {} Items to Trash", keys.len())
            } else {
                "Move to Trash".into()
            },
            Some("trash-2"),
            Some("Del"),
            false,
            true,
            false,
            MenuAction::MoveItemsToTrash(keys.clone()),
        ));
        // Inside a collection the items can leave it and stay in the library.
        if let LibraryView::Collection(collection_key) = &st.view {
            out.push(action_item(
                if keys.len() > 1 {
                    format!("Remove {} Items from Collection", keys.len())
                } else {
                    "Remove Item from Collection".into()
                },
                Some("minus"),
                None,
                false,
                false,
                false,
                MenuAction::ConfirmRemoveItemsFromCollection {
                    collection_key: collection_key.clone(),
                    keys,
                },
            ));
        }
    }

    out
}

pub fn column_picker_menu(
    visible_columns: &[String],
    clicked_column: Option<&str>,
) -> Vec<PopupMenuItem> {
    let mut out = Vec::new();
    if let Some(col_id) = clicked_column {
        out.push(action_item(
            "Autofit this column",
            None,
            None,
            false,
            false,
            false,
            MenuAction::AutofitColumn(col_id.to_owned()),
        ));
    }
    out.push(action_item(
        "Autofit all columns",
        None,
        None,
        false,
        false,
        false,
        MenuAction::AutofitAllColumns,
    ));
    out.push(action_item(
        "Fit columns to window",
        None,
        None,
        false,
        false,
        false,
        MenuAction::FitColumnsToWindow,
    ));
    out.push(PopupMenuItem::Separator);
    out.push(PopupMenuItem::Heading("Visible Columns".into()));
    for &(id, label) in TABLE_PICKER_COLUMNS {
        let matched = visible_columns
            .iter()
            .find(|c| canonical_column_id(c) == id);
        let checked = matched.is_some();
        let toggle_id = matched.cloned().unwrap_or_else(|| id.to_owned());
        out.push(action_item(
            label,
            None,
            None,
            checked,
            false,
            id == "title",
            MenuAction::ToggleColumn(toggle_id),
        ));
    }
    out.push(PopupMenuItem::Separator);
    out.push(action_item(
        "Restore Default Columns",
        Some("rotate-ccw"),
        None,
        false,
        false,
        false,
        MenuAction::RestoreColumnOrder,
    ));
    out
}
