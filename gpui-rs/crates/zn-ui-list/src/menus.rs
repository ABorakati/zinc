use gpui::SharedString;
use zn_i18n::{Arg, MsgId};
use zn_ui_state::{
    AppState, ExtraAction, GroupBy, ItemMenuEntry, ItemSummary, LibraryView, MenuAction,
    PluginColumnDef, PopupMenuItem, QuickSearchMode, SortLevel, ViewMode,
};
use zn_ui_state::backend::tag_columns::TagColumn;
use zn_ui_theme::{tp, tr};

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

pub fn localized_column_label(id: &str) -> SharedString {
    let canon = canonical_column_id(id);
    if !TABLE_PICKER_COLUMNS.iter().any(|(known, _)| *known == canon) {
        return zn_ui_state::backend::list_options::field_name(canon).into();
    }
    if zn_i18n::is_english() {
        return SharedString::from(column_label(id));
    }
    match canonical_column_id(id) {
        "title" => tr(MsgId::ColTitle),
        "creator" => tr(MsgId::ColCreator),
        "year" => tr(MsgId::ColYear),
        "date" => tr(MsgId::ColDate),
        "publication" => tr(MsgId::ColPublication),
        "itemType" => tr(MsgId::ColItemType),
        "citationKey" => tr(MsgId::ColCitekey),
        "tags" => tr(MsgId::ColTags),
        "publisher" => tr(MsgId::ColPublisher),
        "dateAdded" => tr(MsgId::ColDateAdded),
        "dateModified" => tr(MsgId::ColDateModified),
        "attachmentCount" => tr(MsgId::ColAttachments),
        "noteCount" => tr(MsgId::ColNotes),
        other => SharedString::from(column_label(other)),
    }
}

pub fn localized_qmode_label(mode: QuickSearchMode) -> SharedString {
    if zn_i18n::is_english() {
        return SharedString::from(mode.label());
    }
    match mode {
        QuickSearchMode::TitleCreatorYear => tr(MsgId::ToolbarSearchTitleCreatorYear),
        QuickSearchMode::Fields => tr(MsgId::ToolbarSearchAllFields),
        QuickSearchMode::Everything => tr(MsgId::ToolbarSearchEverything),
        QuickSearchMode::Semantic => tr(MsgId::ToolbarSearchSemantic),
        QuickSearchMode::Fulltext => SharedString::from(mode.label()),
    }
}

pub fn localized_group_label(group: GroupBy) -> SharedString {
    if zn_i18n::is_english() {
        return SharedString::from(group.label());
    }
    match group {
        GroupBy::None => tr(MsgId::GroupNone),
        GroupBy::Year => tr(MsgId::GroupByYear),
        GroupBy::ItemType => tr(MsgId::GroupByItemType),
        GroupBy::Publication => tr(MsgId::GroupByPublication),
        GroupBy::FirstAuthor => tr(MsgId::GroupByAuthor),
        GroupBy::DateAdded => tr(MsgId::ColDateAdded),
        GroupBy::DateModified => tr(MsgId::ColDateModified),
        GroupBy::Publisher => tr(MsgId::ColPublisher),
        other => SharedString::from(other.label()),
    }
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
                localized_qmode_label(m),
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
        tr(MsgId::MenuAdvancedSearch),
        Some("sliders-horizontal"),
        adv_search_sc.as_deref(),
        has_adv,
        false,
        false,
        MenuAction::OpenSavedSearchBuilder,
    ));
    if has_adv {
        out.push(action_item(
            tr(MsgId::ListClearAdvancedSearch),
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
    let cite_keys = st.citation_manager_keys();
    let mut out = vec![
        action_item(
            tr(MsgId::MenuQuickCitePicker),
            Some("quote"),
            cite_keys.as_deref(),
            false,
            false,
            false,
            MenuAction::OpenUniversalCitePicker,
        ),
        PopupMenuItem::Separator,
        action_item(
            tr(MsgId::ListImportFileDesc),
            Some("file-input"),
            None,
            false,
            false,
            false,
            MenuAction::OpenImportDialog,
        ),
        action_item(
            tr(MsgId::ListExportLibrary),
            Some("file-output"),
            None,
            false,
            false,
            false,
            MenuAction::OpenExportDialog,
        ),
        PopupMenuItem::Separator,
        action_item(
            tr(MsgId::MenuEmptyTrash),
            Some("trash-2"),
            None,
            false,
            false,
            false,
            MenuAction::ConfirmEmptyTrash,
        ),
        action_item(
            tr(MsgId::SidebarDeleteAutomaticTags),
            Some("tags"),
            None,
            false,
            false,
            false,
            MenuAction::ConfirmDeleteAutomaticTags,
        ),
        PopupMenuItem::Separator,
        action_item(
            tr(MsgId::SidebarDuplicateItems),
            Some("git-merge"),
            None,
            false,
            false,
            false,
            MenuAction::OpenDuplicateMerge,
        ),
        action_item(
            tr(MsgId::MenuManagePlugins),
            Some("puzzle"),
            None,
            false,
            false,
            false,
            MenuAction::OpenPluginManager,
        ),
        PopupMenuItem::Separator,
        action_item(
            tr(MsgId::ListRebuildSearchIndex),
            Some("refresh-cw"),
            None,
            false,
            false,
            false,
            MenuAction::RebuildSearchIndex,
        ),
        #[cfg(not(target_arch = "wasm32"))]
        action_item(
            tr(MsgId::ListIndexMissingFiles),
            Some("file-search"),
            None,
            false,
            false,
            false,
            MenuAction::IndexMissingFiles,
        ),
        action_item(
            tr(match st.view_mode {
                ViewMode::Cards => MsgId::ListCustomiseCards,
                ViewMode::Table => MsgId::MenuCustomiseClassic,
            }),
            Some("sliders-horizontal"),
            None,
            false,
            false,
            false,
            MenuAction::ToggleCustomisePanel,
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
        out.push(PopupMenuItem::Heading(tr(MsgId::MenuPluginsHeading).into()));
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
        tr(MsgId::MenuSettingsEllipsis),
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
        PopupMenuItem::Heading(tr(MsgId::ListMenuViewHeading).into()),
        action_item(
            tr(MsgId::ListViewCards),
            Some("layout-list"),
            None,
            st.view_mode == zn_ui_state::ViewMode::Cards,
            false,
            false,
            MenuAction::SetViewMode(zn_ui_state::ViewMode::Cards),
        ),
        action_item(
            tr(MsgId::ListViewClassicTable),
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
            tr(MsgId::ListAddByIdShort),
            Some("wand-sparkles"),
            None,
            false,
            false,
            false,
            MenuAction::OpenAddByIdentifierDialog,
        ),
        PopupMenuItem::Separator,
        PopupMenuItem::Heading(tr(MsgId::DialogNewItemTitle).into()),
        action_item(
            tr(MsgId::ListNewJournalArticle),
            Some("file-text"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("journalArticle".into()),
        ),
        action_item(
            tr(MsgId::ListNewBook),
            Some("book"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("book".into()),
        ),
        action_item(
            tr(MsgId::ListNewConferencePaper),
            Some("presentation"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("conferencePaper".into()),
        ),
        action_item(
            tr(MsgId::ListNewPreprint),
            Some("file-clock"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("preprint".into()),
        ),
        action_item(
            tr(MsgId::ListNewWebPage),
            Some("globe"),
            None,
            false,
            false,
            false,
            MenuAction::OpenNewItemDialog("webpage".into()),
        ),
        PopupMenuItem::Separator,
        action_item(
            tr(MsgId::MenuNewCollection),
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
    let mut out = vec![PopupMenuItem::Heading(tr(MsgId::ToolbarGroupBy).into())];
    for &g in GroupBy::ALL {
        out.push(action_item(
            localized_group_label(g),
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

/// What the list can be sorted by, with the names: the usual fields, and what else the person chose to see.
fn sort_choices(st: &AppState) -> impl Iterator<Item = (String, SharedString)> + use<> {
    let usual = SORT_OPTION_KEYS.iter().map(|key| ((*key).to_owned(), SortLevel::localized_key_label(key)));
    let more = st.more_sort_keys(SORT_OPTION_KEYS);
    let more: Vec<_> = more.into_iter().map(|key| (key.clone(), st.sort_key_label(&key).into())).collect();
    usual.chain(more)
}

pub fn sort_level_menu(st: &AppState, index: usize, current_key: &str, removable: bool) -> Vec<PopupMenuItem> {
    let mut out = vec![PopupMenuItem::Heading(
        zn_ui_theme::tf(
            MsgId::ListSortLevelBy,
            &[("level", Arg::Int((index + 1) as i64))],
        )
        .to_string(),
    )];
    for (key, label) in sort_choices(st) {
        let dir = st.default_sort_dir(&key);
        out.push(action_item(
            label,
            None,
            None,
            key == current_key,
            false,
            false,
            MenuAction::SetSortLevel {
                index,
                key,
                dir,
            },
        ));
    }
    if removable {
        out.push(PopupMenuItem::Separator);
        out.push(action_item(
            tr(MsgId::ListRemoveSortLevel),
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

/// What the results of a full-text or semantic search can be sorted by. The columns of plugins are not among them.
/// Choosing the current one again turns the order round.
pub fn sort_results_menu(st: &AppState) -> Vec<PopupMenuItem> {
    let now = st.results_sort.as_ref();
    let mut out = vec![
        PopupMenuItem::Heading(tr(MsgId::ToolbarSortBy).into()),
        action_item(tr(MsgId::ListBestMatch), None, None, now.is_none(), false, false, MenuAction::SortResults(None)),
        PopupMenuItem::Separator,
    ];
    for (key, label) in sort_choices(st).filter(|(key, _)| !zn_ui_state::backend::is_plugin_column_id(key)) {
        let current = now.filter(|level| level.key == key);
        let dir = current.map_or_else(|| st.default_sort_dir(&key), |level| level.dir.flip());
        let action = MenuAction::SortResults(Some(SortLevel { key, dir }));
        out.push(action_item(label, None, None, current.is_some(), false, false, action));
    }
    out
}

pub fn add_sort_level_menu(st: &AppState, existing: &[SortLevel]) -> Vec<PopupMenuItem> {
    let mut out = vec![PopupMenuItem::Heading(tr(MsgId::ListThenSortBy).into())];
    for (key, label) in sort_choices(st) {
        if existing.iter().any(|l| l.key == key) {
            continue;
        }
        out.push(action_item(
            label,
            None,
            None,
            false,
            false,
            false,
            MenuAction::AddSortLevel { key },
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
                tr(MsgId::ItemMenuRelateItems),
                Some("link"),
                None,
                false,
                false,
                disabled,
                MenuAction::RelateSelectedItems,
            ),
            action_item(
                tr(MsgId::ItemMenuUnrelateItems),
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
        tr(MsgId::ItemMenuCustomiseMenu),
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
        format!("{} ›", tr(MsgId::ItemMenuMore)),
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
            tr(MsgId::ItemMenuFindPdfViaLibrary),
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
    prepended.push(PopupMenuItem::Heading(tr(MsgId::ItemMenuRecentlyUsed).into()));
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
                    tr(MsgId::ItemMenuShowFile),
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
                    tr(MsgId::ItemMenuFindFullText),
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
                    tr(MsgId::MenuFindReferenceUpdates),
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
                        tr(MsgId::ItemMenuRetrieveMetadata),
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
                    tr(MsgId::ItemMenuRetrieveMetadataFromPdf),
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
                        tr(MsgId::ItemMenuEditTitle),
                        Some("type"),
                        None,
                        false,
                        false,
                        st.is_active_library_readonly(),
                        MenuAction::EditAttachmentTitle(item.key.clone()),
                    ));
                }
                out.extend(st.rename_file_entries(item, keys));
                out.push(action_item(
                    tr(MsgId::ItemMenuMoveFilesToFolder),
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
                    tr(MsgId::ItemMenuCopyFilesToFolder),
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
                    tr(MsgId::ItemMenuConvertLinkedToStored),
                    Some("file-input"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::ConvertAttachmentToStored(keys.to_vec()),
                ));
                out.push(action_item(
                    tr(MsgId::ItemMenuAttachNewestFile),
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
                        tp(
                            MsgId::ItemMenuRemoveItemsFromCollection,
                            keys.len() as i64,
                            &[("count", Arg::Int(keys.len() as i64))],
                        )
                    } else {
                        tr(MsgId::ItemMenuRemoveFromCollection)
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
            // Duplicate Item copies top-level items into the same library.
            if !in_trash && !st.is_active_library_readonly() {
                out.push(action_item(
                    if keys.len() > 1 {
                        tr(MsgId::SidebarDuplicateItems)
                    } else {
                        tr(MsgId::ItemMenuDuplicateItem)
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
        ItemMenuEntry::CopyTo => {
            if !in_trash && !st.copy_targets().is_empty() {
                out.push(action_item(
                    tr(MsgId::ItemMenuCopyTo),
                    Some("folders"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::CopyItemsTo(keys.to_vec()),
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
                    tr(MsgId::ItemMenuCreateParentItem),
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
                        tr(MsgId::ItemMenuMergeItems),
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
                if starred {
                    tr(MsgId::ItemMenuRemoveStar)
                } else {
                    tr(MsgId::ItemMenuStarItem)
                },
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
                tr(MsgId::ItemMenuCopyCitation),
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
                tr(MsgId::ItemMenuCopyBibliography),
                Some("quote"),
                sc.as_deref(),
                false,
                false,
                false,
                MenuAction::CopyBibliography(item.key.clone()),
            ));
        }
        ItemMenuEntry::QuickCopy => out.push(action_item(
            tr(MsgId::ItemMenuQuickCopyCitation),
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
                    tr(MsgId::ItemMenuCopyDoi),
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
                    if keys.len() > 1 {
                        tr(MsgId::ItemMenuCopyLinks)
                    } else {
                        tr(MsgId::ItemMenuCopyLink)
                    },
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
                    tr(MsgId::ItemMenuPinCitekey),
                    Some("pin"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::PinCitekey(item.key.clone()),
                ));
                out.push(action_item(
                    tr(MsgId::ItemMenuCopyCitekey),
                    Some("key-round"),
                    None,
                    false,
                    false,
                    false,
                    MenuAction::CopyCitationKeys(keys.to_vec()),
                ));
                out.push(action_item(
                    tr(MsgId::ItemMenuRefreshCitekey),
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
        ItemMenuEntry::Export => {
            out.push(st.item_menu_export_entry(keys));
        }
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
                    tr(MsgId::ItemMenuAddToAiChat),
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
                        tp(
                            MsgId::ItemMenuRestoreItems,
                            keys.len() as i64,
                            &[("count", Arg::Int(keys.len() as i64))],
                        )
                    } else {
                        tr(MsgId::ItemMenuRestoreFromTrash)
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
                        tp(
                            MsgId::ItemMenuDeleteItemsPermanently,
                            keys.len() as i64,
                            &[("count", Arg::Int(keys.len() as i64))],
                        )
                    } else {
                        tr(MsgId::ItemMenuDeletePermanently)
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
                        tp(
                            MsgId::ItemMenuMoveItemsToTrash,
                            keys.len() as i64,
                            &[("count", Arg::Int(keys.len() as i64))],
                        )
                    } else {
                        tr(MsgId::ItemMenuMoveToTrash)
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
    tag_columns: &[TagColumn],
    clicked_column: Option<&str>,
) -> Vec<PopupMenuItem> {
    let mut out = Vec::new();
    if let Some(col_id) = clicked_column {
        out.push(action_item(
            tr(MsgId::ListAutofitColumn),
            None,
            None,
            false,
            false,
            false,
            MenuAction::AutofitColumn(col_id.to_owned()),
        ));
    }
    out.push(action_item(
        tr(MsgId::ListAutofitAllColumns),
        None,
        None,
        false,
        false,
        false,
        MenuAction::AutofitAllColumns,
    ));
    out.push(action_item(
        tr(MsgId::ListFitColumnsToWindow),
        None,
        None,
        false,
        false,
        false,
        MenuAction::FitColumnsToWindow,
    ));
    out.push(PopupMenuItem::Separator);
    out.push(PopupMenuItem::Heading(tr(MsgId::ListVisibleColumns).into()));
    for &(id, _label) in TABLE_PICKER_COLUMNS {
        let matched = visible_columns
            .iter()
            .find(|c| canonical_column_id(c) == id);
        let checked = matched.is_some();
        let toggle_id = matched.cloned().unwrap_or_else(|| id.to_owned());
        out.push(action_item(
            localized_column_label(id),
            None,
            None,
            checked,
            false,
            id == "title",
            MenuAction::ToggleColumn(toggle_id),
        ));
    }
    out.push(PopupMenuItem::Separator);
    if !tag_columns.is_empty() {
        out.push(PopupMenuItem::Heading(tr(MsgId::TagColumns).into()));
        for column in tag_columns {
            let id = column.id();
            let shown = visible_columns.contains(&id);
            out.push(action_item(&column.title, None, None, shown, false, false, MenuAction::ToggleColumn(id)));
        }
    }
    if let Some(column) = clicked_column.and_then(|id| tag_columns.iter().find(|column| column.id() == id)) {
        let label = zn_ui_theme::tf(MsgId::TagColumnEdit, &[("title", Arg::Text(&column.title))]);
        let action = MenuAction::OpenTagColumnDialog(Some(column.tag.clone()));
        out.push(action_item(label, Some("pencil"), None, false, false, false, action));
    }
    let add = MenuAction::OpenTagColumnDialog(None);
    out.push(action_item(tr(MsgId::TagColumnAddToTable), Some("plus"), None, false, false, false, add));
    let mut plugin_columns = plugin_columns.iter().filter(|c| c.in_picker).peekable();
    if plugin_columns.peek().is_some() {
        out.push(PopupMenuItem::Separator);
        out.push(PopupMenuItem::Heading(tr(MsgId::ListPluginColumns).into()));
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
        tr(MsgId::ListRestoreDefaultColumns),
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
