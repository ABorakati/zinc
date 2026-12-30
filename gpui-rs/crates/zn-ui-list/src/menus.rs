use zn_ui_state::{
    AppState, ExtraAction, GroupBy, ItemMenuEntry, ItemSummary, LibraryView, MenuAction,
    PluginColumnDef, PopupMenuItem, QuickSearchMode, SortLevel,
};

use crate::groups::{field_str, is_regular, is_starred, open_icon, open_label};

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

fn shortcut_hint(st: &AppState, id: &str) -> Option<String> {
    let text = st.shortcuts.display(id);
    (text != "Not set").then_some(text)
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

pub fn quick_search_mode_menu(st: &AppState) -> Vec<PopupMenuItem> {
    let adv_search_sc = shortcut_hint(st, "library.advanced_search");
    let has_adv = st.active_advanced_search.is_some();
    let mut out: Vec<PopupMenuItem> = QuickSearchMode::ALL
        .iter()
        .copied()
        .filter(|&m| m != QuickSearchMode::Semantic || st.semantic.enabled)
        .map(|m| {
            action_item(
                m.label(),
                None,
                None,
                m == st.qmode,
                false,
                false,
                MenuAction::SetQuickSearchMode(m),
            )
        })
        .collect();
    out.push(PopupMenuItem::Separator);
    out.push(action_item(
        "Advanced Search…",
        Some("sliders-horizontal"),
        adv_search_sc.as_deref(),
        has_adv,
        false,
        false,
        MenuAction::OpenSavedSearchBuilder,
    ));
    if has_adv {
        out.push(action_item(
            "Clear Advanced Search",
            Some("x"),
            None,
            false,
            false,
            false,
            MenuAction::ClearAdvancedSearch,
        ));
    }
    out
}

pub fn is_plugin_enabled(st: &AppState, plugin_id: &str) -> bool {
    !st.plugins
        .plugins
        .iter()
        .any(|p| p.id == plugin_id && !p.enabled)
}

pub fn tools_menu(st: &AppState) -> Vec<PopupMenuItem> {
    let settings_sc = shortcut_hint(st, "app.settings");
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
            "Customize Cards…",
            Some("sliders-horizontal"),
            None,
            false,
            false,
            false,
            MenuAction::OpenCustomizeCards,
        ),
    ];

    let plugin_tools: Vec<_> = st
        .plugins
        .menus
        .iter()
        .filter(|m| m.location == "tools" && is_plugin_enabled(st, &m.plugin_id))
        .collect();
    #[cfg(not(target_arch = "wasm32"))]
    let plugin_menu = st.plugin_tools_menu_items();
    #[cfg(target_arch = "wasm32")]
    let plugin_menu: Vec<PopupMenuItem> = Vec::new();
    if !plugin_tools.is_empty() || !plugin_menu.is_empty() {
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
        settings_sc.as_deref(),
        false,
        false,
        false,
        MenuAction::OpenSettingsSection("general".into()),
    ));
    out
}

/// Overflow menu used when the item list toolbar is ultra-narrow (`< 340px`),
/// combining view-mode switching with the regular Tools menu items.
pub fn toolbar_overflow_menu(st: &AppState) -> Vec<PopupMenuItem> {
    let mut out = vec![
        PopupMenuItem::Heading("View".into()),
        action_item(
            "List View",
            Some("layout-list"),
            None,
            st.view_mode == zn_ui_state::ViewMode::Cards,
            false,
            false,
            MenuAction::SetViewMode(zn_ui_state::ViewMode::Cards),
        ),
        action_item(
            "Classic Table",
            Some("table-2"),
            None,
            st.view_mode == zn_ui_state::ViewMode::Table,
            false,
            false,
            MenuAction::SetViewMode(zn_ui_state::ViewMode::Table),
        ),
        PopupMenuItem::Separator,
    ];
    out.extend(tools_menu(st));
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

/// The item right-click menu: the entries Settings > General > Item menu shows at the top level
/// (Zotero's order and grouping by default) and a "More" submenu with the rest.
pub fn item_context_menu(st: &AppState, item: &ItemSummary) -> Vec<PopupMenuItem> {
    let keys = if st.is_selected(&item.key) && st.selected_keys.len() > 1 {
        st.selected_keys.clone()
    } else {
        vec![item.key.clone()]
    };
    let mut top: Vec<(u8, Vec<PopupMenuItem>)> = Vec::new();
    let mut more: Vec<(u8, Vec<PopupMenuItem>)> = Vec::new();
    for &(entry, shown) in st.item_menu.entries() {
        let items = item_menu_entry_items(st, item, &keys, entry);
        if items.is_empty() {
            continue;
        }
        let side = if shown { &mut top } else { &mut more };
        side.push((entry.group(), items));
    }

    if st.view != LibraryView::Trash && st.selected_keys.len() >= 2 {
        let disabled = st.is_active_library_readonly();
        let relate_items = vec![
            action_item(
                "Relate Items",
                Some("link"),
                None,
                false,
                false,
                disabled,
                MenuAction::RelateSelectedItems,
            ),
            action_item(
                "Unrelate Items",
                Some("x"),
                None,
                false,
                false,
                disabled,
                MenuAction::UnrelateSelectedItems,
            ),
        ];
        if let Some(pos) = top.iter().rposition(|(g, _)| *g == 2) {
            top.insert(pos + 1, (2, relate_items));
        } else {
            top.push((2, relate_items));
        }
    }

    let mut out = join_menu_groups(top);
    let mut more_items = join_menu_groups(more);
    if !more_items.is_empty() {
        more_items.push(PopupMenuItem::Separator);
    }
    more_items.push(action_item(
        "Customise menu…",
        Some("settings"),
        None,
        false,
        false,
        false,
        MenuAction::OpenSettingsSection("general".into()),
    ));
    if !out.is_empty() {
        out.push(PopupMenuItem::Separator);
    }
    out.push(action_item(
        "More ›",
        Some("ellipsis"),
        None,
        false,
        false,
        false,
        MenuAction::Extra(ExtraAction::Enter(more_items)),
    ));
    out
}

/// Entries of one group sit together; a divider goes between neighbouring groups.
fn join_menu_groups(parts: Vec<(u8, Vec<PopupMenuItem>)>) -> Vec<PopupMenuItem> {
    let mut out = Vec::new();
    let mut last_group = None;
    for (group, items) in parts {
        if last_group.is_some_and(|g| g != group) {
            out.push(PopupMenuItem::Separator);
        }
        last_group = Some(group);
        out.extend(items);
    }
    out
}

/// "Find PDF via library sign-in", when the library's sign-in page can fetch this item's PDF.
#[cfg(not(target_arch = "wasm32"))]
fn find_pdf_via_library_entry(st: &AppState, item: &ItemSummary) -> Option<PopupMenuItem> {
    (st.view != LibraryView::Trash && st.can_find_pdf_via_library(&item.key)).then(|| {
        action_item(
            "Find PDF via library sign-in",
            Some("shield"),
            None,
            false,
            false,
            false,
            MenuAction::FindPdfViaLibrary(item.key.clone()),
        )
    })
}

#[cfg(target_arch = "wasm32")]
fn find_pdf_via_library_entry(_st: &AppState, _item: &ItemSummary) -> Option<PopupMenuItem> {
    None
}

fn collect_checked_collections(
    items: &[PopupMenuItem],
    out: &mut std::collections::HashSet<String>,
) {
    for item in items {
        if let PopupMenuItem::Action {
            checked, action, ..
        } = item
        {
            match action {
                MenuAction::Extra(ExtraAction::AddToCollection { collection, .. }) if *checked => {
                    out.insert(collection.clone());
                }
                MenuAction::Extra(ExtraAction::Enter(sub)) => {
                    collect_checked_collections(sub, out);
                }
                _ => {}
            }
        }
    }
}

fn add_to_collection_menu_entry(
    st: &AppState,
    item: &ItemSummary,
    keys: &[String],
) -> PopupMenuItem {
    let mut entry = st.item_menu_add_to_collection_entry(item, keys);
    let PopupMenuItem::Action {
        disabled: false,
        action: MenuAction::Extra(ExtraAction::Enter(tree)),
        ..
    } = &mut entry
    else {
        return entry;
    };
    let recent = st.recent_collections_with_paths();
    if recent.is_empty() {
        return entry;
    }
    let mut checked_cols = std::collections::HashSet::new();
    collect_checked_collections(tree, &mut checked_cols);

    let mut prepended = Vec::with_capacity(recent.len().min(5) + 2);
    prepended.push(PopupMenuItem::Heading("Recently Used".into()));
    for (col_key, full_path) in recent.into_iter().take(5) {
        let already = checked_cols.contains(&col_key);
        prepended.push(action_item(
            full_path,
            Some("folder"),
            None,
            already,
            false,
            already,
            MenuAction::Extra(ExtraAction::AddToCollection {
                keys: keys.to_vec(),
                collection: col_key,
            }),
        ));
    }
    if !tree.is_empty() {
        prepended.push(PopupMenuItem::Separator);
    }
    prepended.extend(std::mem::take(tree));
    *tree = prepended;
    entry
}

/// What one entry of the item menu adds for this item and selection: nothing when it does not
/// apply (the entry then leaves no gap).
fn item_menu_entry_items(
    st: &AppState,
    item: &ItemSummary,
    keys: &[String],
    entry: ItemMenuEntry,
) -> Vec<PopupMenuItem> {
    let in_trash = st.view == LibraryView::Trash;
    let mut out = Vec::new();
    match entry {
        ItemMenuEntry::Open => {
            if let Some(ref pa) = item.primary_attachment {
                out.push(action_item(
                    open_label(&pa.content_type),
                    Some(open_icon(&pa.content_type)),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::OpenItemPrimary(item.key.clone()),
                ));
            } else {
                out.push(st.item_menu_open_entry(item));
            }
        }
        // Of one item: several could start as many apps.
        ItemMenuEntry::OpenWith => {
            if keys.len() == 1 {
                out.extend(st.item_open_with_entries(item));
            }
        }
        ItemMenuEntry::ShowFile => {
            if !in_trash {
                out.push(action_item(
                    "Show File",
                    Some("folder-open"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::ShowAttachmentFile(keys.to_vec()),
                ));
            }
        }
        ItemMenuEntry::Locate => out.push(st.item_menu_locate_entry(item)),
        ItemMenuEntry::References => out.extend(st.item_menu_references_entry(item, keys)),
        ItemMenuEntry::AddNote => out.extend(st.item_menu_add_note_entry(item, keys)),
        ItemMenuEntry::AddAttachment => out.extend(st.item_menu_add_attachment_entry(item, keys)),
        ItemMenuEntry::FindFullText => {
            if is_regular(item) {
                out.push(action_item(
                    "Find full text",
                    Some("download"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::FindFullText(item.key.clone()),
                ));
                out.extend(find_pdf_via_library_entry(st, item));
            }
        }
        ItemMenuEntry::FindReferenceUpdates =>
        {
            #[cfg(not(target_arch = "wasm32"))]
            if !in_trash && is_regular(item) {
                let target_keys = if keys.len() > 1 {
                    keys.to_vec()
                } else {
                    vec![item.key.clone()]
                };
                out.push(action_item(
                    "Find Reference Updates…",
                    Some("refresh-cw"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::FindReferenceUpdates(target_keys),
                ));
            }
        }
        ItemMenuEntry::RetrieveMetadata => {
            if !in_trash
                && item.item_type == "attachment"
                && st.is_retrievable_pdf_attachment(&item.key)
            {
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
                }
            } else if !in_trash
                && let Some(att_key) = st.retrievable_pdf_for_sparse_parent(&item.key)
            {
                out.push(action_item(
                    "Retrieve Metadata from PDF",
                    Some("wand-sparkles"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::RetrieveMetadataFromChildPdf {
                        parent_key: item.key.clone(),
                        attachment_key: att_key,
                    },
                ));
            }
        }
        ItemMenuEntry::FileTools => {
            if !in_trash {
                if keys.len() == 1 && item.item_type == "attachment" {
                    out.push(action_item(
                        "Edit Title…",
                        Some("type"),
                        None,
                        false,
                        false,
                        st.is_active_library_readonly(),
                        MenuAction::EditAttachmentTitle(item.key.clone()),
                    ));
                }
                out.push(action_item(
                    "Rename File from Parent Metadata",
                    Some("file-pen"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::RenameAttachmentFromMetadata(keys.to_vec()),
                ));
                out.push(action_item(
                    "Rename File…",
                    Some("edit"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::RenameAttachmentFile(keys.to_vec()),
                ));
                out.push(action_item(
                    "Move Files to Folder…",
                    Some("folder-open"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::MoveAttachmentFiles {
                        keys: keys.to_vec(),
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
                        keys: keys.to_vec(),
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
                    MenuAction::ConvertAttachmentToStored(keys.to_vec()),
                ));
                out.push(action_item(
                    "Attach Newest File from Folder",
                    Some("download"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::AttachNewestFile(keys.to_vec()),
                ));
            }
        }
        ItemMenuEntry::AddToCollection => {
            out.push(add_to_collection_menu_entry(st, item, keys));
        }
        ItemMenuEntry::ShowInCollection => out.push(st.item_menu_show_in_collection_entry(item)),
        ItemMenuEntry::MyPublications => out.extend(st.item_menu_publications_entry(item, keys)),
        ItemMenuEntry::RemoveFromCollection => {
            // Inside a collection the items can leave it and stay in the library.
            if let (false, LibraryView::Collection(collection_key)) = (in_trash, &st.view) {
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
                        keys: keys.to_vec(),
                    },
                ));
            }
        }
        ItemMenuEntry::DuplicateItem => {
            // Duplicate Item copies top-level items.
            if !in_trash {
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
                    MenuAction::DuplicateItems(keys.to_vec()),
                ));
            }
        }
        ItemMenuEntry::CreateParent => {
            // Create Parent Item is for a standalone attachment or note.
            if !in_trash
                && keys.len() == 1
                && matches!(item.item_type.as_str(), "attachment" | "note")
            {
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
        }
        ItemMenuEntry::MergeItems => {
            if !in_trash {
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
        }
        ItemMenuEntry::MarkRead => out.extend(st.item_menu_mark_read_entries(keys)),
        ItemMenuEntry::Star => {
            let starred = is_starred(item);
            out.push(action_item(
                if starred { "Remove Star" } else { "Star Item" },
                Some("star"),
                None,
                starred,
                false,
                false,
                MenuAction::ToggleStar(item.key.clone()),
            ));
        }
        ItemMenuEntry::CopyCitation => {
            let sc = shortcut_hint(st, "library.copy_citation");
            out.push(action_item(
                "Copy Citation",
                Some("copy"),
                sc.as_deref(),
                false,
                false,
                false,
                MenuAction::CopyCitation(item.key.clone()),
            ));
        }
        ItemMenuEntry::CopyBibliography => {
            let sc = shortcut_hint(st, "library.copy_bibliography");
            out.push(action_item(
                "Copy Bibliography",
                Some("quote"),
                sc.as_deref(),
                false,
                false,
                false,
                MenuAction::CopyBibliography(item.key.clone()),
            ));
        }
        ItemMenuEntry::QuickCopy => out.push(action_item(
            "Drag / Quick Copy Citation",
            Some("clipboard-copy"),
            Some("Shift+Drag"),
            false,
            false,
            false,
            MenuAction::CopyBibliography(item.key.clone()),
        )),
        ItemMenuEntry::CopyDoi => {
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
        }
        // Links open the desktop app, which does not know the library of the browser edition.
        ItemMenuEntry::CopyLink => {
            if cfg!(not(target_arch = "wasm32")) {
                out.push(action_item(
                    if keys.len() > 1 { "Copy Links" } else { "Copy Link" },
                    Some("link"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::CopyLinks(keys.to_vec()),
                ));
            }
        }
        ItemMenuEntry::CitationKey => {
            if is_regular(item) {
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
                    MenuAction::CopyCitationKeys(keys.to_vec()),
                ));
                out.push(action_item(
                    "Refresh Citation Key",
                    Some("refresh-cw"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::RefreshCitationKeys(keys.to_vec()),
                ));
            }
        }
        ItemMenuEntry::CreateBibliography => {
            out.push(st.item_menu_create_bibliography_entry(keys));
        }
        ItemMenuEntry::Export => out.push(st.item_menu_export_entry(keys)),
        ItemMenuEntry::StorageFolder => out.extend(st.item_menu_storage_entry(item, keys)),
        ItemMenuEntry::PluginActions => {
            for entry in st
                .plugins
                .menus
                .iter()
                .filter(|m| m.location == "item" && is_plugin_enabled(st, &m.plugin_id))
            {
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
            #[cfg(not(target_arch = "wasm32"))]
            out.extend(st.plugin_item_menu_items(keys));
        }
        ItemMenuEntry::AddToAiChat => {
            if st.ai_chat.enabled && !in_trash {
                out.push(action_item(
                    "Add to AI Chat",
                    Some("message-square-sparkle"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::Extra(ExtraAction::AddToAiChat(keys.to_vec())),
                ));
            }
        }
        ItemMenuEntry::Trash => {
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
                    MenuAction::RestoreItems(keys.to_vec()),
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
                    MenuAction::ConfirmDeletePermanently(keys.to_vec()),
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
                    MenuAction::MoveItemsToTrash(keys.to_vec()),
                ));
            }
        }
    }
    out
}

pub fn column_picker_menu(
    visible_columns: &[String],
    plugin_columns: &[PluginColumnDef],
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
    let mut plugin_columns = plugin_columns.iter().filter(|c| c.in_picker).peekable();
    if plugin_columns.peek().is_some() {
        out.push(PopupMenuItem::Separator);
        out.push(PopupMenuItem::Heading("Plugin Columns".into()));
        for column in plugin_columns {
            out.push(action_item(
                &column.label,
                None,
                None,
                visible_columns.contains(&column.id),
                false,
                false,
                MenuAction::ToggleColumn(column.id.clone()),
            ));
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use zn_ui_state::Collection;

    fn stub_item(key: &str) -> ItemSummary {
        ItemSummary {
            key: key.into(),
            item_type: "journalArticle".into(),
            title: key.into(),
            creators_summary: String::new(),
            year: None,
            publication: None,
            date_added: String::new(),
            primary_attachment: None,
            attachment_count: 0,
            note_count: 0,
            fields: None,
            creators: None,
            tags: None,
        }
    }

    fn stub_collection(key: &str, name: &str, parent_key: Option<&str>) -> Collection {
        Collection {
            key: key.into(),
            name: name.into(),
            parent_key: parent_key.map(str::to_owned),
            item_count: 0,
            library_id: None,
        }
    }

    #[test]
    fn tools_menu_customize_cards_dispatches_open_customize_cards() {
        let st = AppState::open(None, true).expect("demo state");
        let items = tools_menu(&st);
        let found = items.iter().find_map(|item| match item {
            PopupMenuItem::Action { label, action, .. } if label.contains("Customize Cards") => {
                Some(action.clone())
            }
            _ => None,
        });
        assert!(
            matches!(found, Some(MenuAction::OpenCustomizeCards)),
            "expected MenuAction::OpenCustomizeCards, got {found:?}"
        );
    }

    #[test]
    fn add_to_collection_submenu_prepends_up_to_five_recent_full_paths() {
        let mut st = AppState::open(None, true).expect("demo state");
        st.collections = vec![
            stub_collection("ROOT", "Medicine", None),
            stub_collection("CHILD", "Surgery", Some("ROOT")),
            stub_collection("GRAND", "Transplant", Some("CHILD")),
            stub_collection("C4", "Four", None),
            stub_collection("C5", "Five", None),
            stub_collection("C6", "Six", None),
        ];
        let item = stub_item("ITEM1");

        // No recent collections: no "Recently Used" heading or separator prepended.
        st.recent_collection_keys.clear();
        let entry_empty = add_to_collection_menu_entry(&st, &item, &[item.key.clone()]);
        match entry_empty {
            PopupMenuItem::Action {
                action: MenuAction::Extra(ExtraAction::Enter(sub)),
                ..
            } => {
                assert!(
                    !matches!(sub.first(), Some(PopupMenuItem::Heading(h)) if h == "Recently Used")
                );
            }
            other => panic!("expected Enter submenu, got {other:?}"),
        }

        // Six recent keys: capped at 5, most-recent-first, full "Parent / Child" paths, then Separator.
        st.recent_collection_keys = vec![
            "GRAND".into(),
            "C6".into(),
            "C5".into(),
            "C4".into(),
            "CHILD".into(),
            "ROOT".into(),
        ];
        let menu = item_context_menu(&st, &item);
        let sub = menu
            .into_iter()
            .find_map(|entry| match entry {
                PopupMenuItem::Action {
                    label,
                    action: MenuAction::Extra(ExtraAction::Enter(sub)),
                    ..
                } if label.starts_with("Add to collection") => Some(sub),
                _ => None,
            })
            .expect("Add to collection submenu");

        assert!(matches!(sub.first(), Some(PopupMenuItem::Heading(h)) if h == "Recently Used"));
        let expected = [
            ("GRAND", "Medicine / Surgery / Transplant"),
            ("C6", "Six"),
            ("C5", "Five"),
            ("C4", "Four"),
            ("CHILD", "Medicine / Surgery"),
        ];
        for (idx, (exp_key, exp_path)) in expected.iter().enumerate() {
            match &sub[idx + 1] {
                PopupMenuItem::Action {
                    label,
                    icon,
                    action: MenuAction::Extra(ExtraAction::AddToCollection { keys, collection }),
                    ..
                } => {
                    assert_eq!(label, exp_path);
                    assert_eq!(icon.as_deref(), Some("folder"));
                    assert_eq!(keys, &[item.key.clone()]);
                    assert_eq!(collection, exp_key);
                }
                other => panic!("unexpected recent entry at {idx}: {other:?}"),
            }
        }
        assert!(matches!(sub.get(6), Some(PopupMenuItem::Separator)));
    }

    #[test]
    fn item_context_menu_shows_relate_and_unrelate_only_for_multi_selection_outside_trash() {
        let mut st = AppState::open(None, true).expect("demo state");
        let item = stub_item("A");

        let has_action =
            |items: &[PopupMenuItem], needle: &str, expected_icon: &str, is_relate: bool| {
                items.iter().any(|entry| match entry {
                    PopupMenuItem::Action {
                        label,
                        icon,
                        action,
                        ..
                    } => {
                        label == needle
                            && icon.as_deref() == Some(expected_icon)
                            && if is_relate {
                                matches!(action, MenuAction::RelateSelectedItems)
                            } else {
                                matches!(action, MenuAction::UnrelateSelectedItems)
                            }
                    }
                    _ => false,
                })
            };

        // Single selection: hidden.
        st.selected_keys = vec!["A".into()];
        let single = item_context_menu(&st, &item);
        assert!(!has_action(&single, "Relate Items", "link", true));
        assert!(!has_action(&single, "Unrelate Items", "x", false));

        // Multi selection: shown.
        st.selected_keys = vec!["A".into(), "B".into()];
        let multi = item_context_menu(&st, &item);
        assert!(has_action(&multi, "Relate Items", "link", true));
        assert!(has_action(&multi, "Unrelate Items", "x", false));

        // Trash view: hidden even with multi selection.
        st.view = LibraryView::Trash;
        let trash = item_context_menu(&st, &item);
        assert!(!has_action(&trash, "Relate Items", "link", true));
        assert!(!has_action(&trash, "Unrelate Items", "x", false));
    }
}
