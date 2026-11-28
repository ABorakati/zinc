use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use gpui::{ClipboardItem, Context, Pixels, Point};
use serde_json::{Map, Value, json};
use zn_db::db::{
    attachments::get_attachment_with_base,
    collections::{
        Collection, CreateCollectionOptions, UpdateCollectionPatch, create_collection,
        delete_collection, list_collections, update_collection,
    },
    items::{
        ChildSummary, CreateItemOptions, ItemDetail, ItemGroup, ItemSummary, ListOptions,
        create_item, get_item_detail, list_item_groups, list_items, patch_item,
    },
    libraries::{Library, USER_LIBRARY, list_libraries},
    rusqlite_backend::RusqliteBackend,
    tags::{
        TagColor, TagCount, add_tags, get_tag_colors, list_tags, remove_tags, set_tag_colors,
    },
};
use zn_ops::{
    duplicates::{DetectOptions, detect_duplicates},
    maintenance::{erase_items, trashed_keys},
};
use zn_search::{
    search::fts::{SearchHit, SearchOpts, search_items},
    searches::store::list_saved_searches,
};
use zn_ui_theme::tokens::{ColorSchemeId, FontChoice, ThemeMode, ThemeTokens};

use crate::demo::seed_demo_library;
use crate::types::*;

pub struct AppState {
    db: RusqliteBackend,
    pub db_path: String,
    pub attachments_base_dir: Option<String>,
    pub is_demo: bool,

    // Tabs & layout
    pub active_tab: ActiveTab,
    pub reader_tabs: Vec<ReaderTabInfo>,
    pub settings_open: bool,
    pub left_open: bool,
    pub right_open: bool,
    pub show_menubar: bool,
    pub sidebar_width: f32,
    pub itempane_width: f32,
    pub collections_fraction: f32,
    pub library_section_open: bool,
    pub collections_section_open: bool,
    pub tags_section_open: bool,
    pub show_auto_tags: bool,

    // Library / sidebar data
    pub libraries: Vec<Library>,
    pub library_id: i64,
    pub view: LibraryView,
    pub collections: Vec<Collection>,
    pub expanded_collections: HashSet<String>,
    pub saved_searches: Vec<SavedSearchInfo>,
    pub tags: Vec<TagCount>,
    pub tag_colors: HashMap<String, TagColor>,
    pub tag_filter: Vec<String>,
    pub tag_search_query: String,
    pub duplicate_count: i64,

    // List query & display state
    pub filter_query: String,
    pub qmode: QuickSearchMode,
    pub view_mode: ViewMode,
    pub card_density: CardDensity,
    pub show_card_tags: bool,
    pub show_card_star: bool,
    pub show_card_icons: bool,
    pub show_unread_dots: bool,
    pub group_by: GroupBy,
    pub sort_levels: Vec<SortLevel>,
    pub collapsed_groups: HashSet<String>,
    pub visible_columns: Vec<String>,
    pub column_widths: HashMap<String, f32>,

    // Items & selection
    pub items: Vec<ItemSummary>,
    pub total_items: i64,
    pub groups: Vec<ItemGroup>,
    pub fulltext_hits: Vec<SearchHit>,
    pub fulltext_total: i64,
    pub selected_keys: Vec<String>,
    pub primary_selected: Option<String>,
    pub focus_index: usize,
    pub expanded_items: HashSet<String>,
    pub item_children: HashMap<String, Vec<ChildSummary>>,
    pub selected_detail: Option<ItemDetail>,
    pub read_keys: HashSet<String>,

    // Item pane UI state
    pub active_itempane_section: String,
    pub collapsed_itempane_sections: HashSet<String>,
    pub editing_note_key: Option<String>,
    pub editing_field: Option<String>,

    // Settings state
    pub settings_section: String,
    pub settings_query: String,
    pub theme_mode: ThemeMode,
    pub color_scheme: ColorSchemeId,
    pub custom_accent: String,
    pub font_choice: FontChoice,
    pub base_font_size: f32,
    pub cite_engine: CiteEngine,
    pub cite_style: String,
    pub reader_default_zoom: String,
    pub reader_appearance: String,
    pub reader_scroll_mode: String,
    pub reader_spread_mode: String,
    pub reader_open_reading_view: bool,
    pub auto_attach_pdfs: bool,
    pub auto_tag: bool,
    pub openurl_resolver: String,
    pub sync_status: SyncState,

    // Overlays
    pub open_menu: Option<OpenMenu>,
    pub open_dialog: Option<ActiveDialog>,
    pub toasts: Vec<ToastMessage>,
    next_toast_id: u64,
}

impl AppState {
    pub fn open(db_path_opt: Option<String>, demo: bool) -> anyhow::Result<Self> {
        let (db, db_path, attachments_base_dir, is_demo) = if demo {
            let db = RusqliteBackend::open_library(":memory:")?;
            let sample_pdf = find_sample_pdf();
            seed_demo_library(&db, sample_pdf.as_deref());
            (db, ":memory:".to_owned(), None, true)
        } else if let Some(path) = db_path_opt {
            let base = PathBuf::from(&path)
                .parent()
                .map(|p| p.join("attachments").to_string_lossy().into_owned());
            let db = RusqliteBackend::open_library(&path)?;
            (db, path, base, false)
        } else {
            // Safe default: check user config dir DB, else fall back to in-memory demo so we never touch repo `data/library.sqlite`.
            let user_db = default_user_db_path();
            if let Some(p) = user_db.filter(|p| p.exists()) {
                let path = p.to_string_lossy().into_owned();
                let base = p.parent().map(|d| d.join("attachments").to_string_lossy().into_owned());
                let db = RusqliteBackend::open_library(&path)?;
                (db, path, base, false)
            } else {
                let db = RusqliteBackend::open_library(":memory:")?;
                let sample_pdf = find_sample_pdf();
                seed_demo_library(&db, sample_pdf.as_deref());
                (db, ":memory:".to_owned(), None, true)
            }
        };

        let prefs = load_prefs();
        let mut col_widths = HashMap::new();
        col_widths.insert("title".into(), 360.0);
        col_widths.insert("creator".into(), 160.0);
        col_widths.insert("year".into(), 72.0);
        col_widths.insert("publicationTitle".into(), 180.0);
        col_widths.insert("dateAdded".into(), 112.0);
        col_widths.insert("attachments".into(), 40.0);

        let mut state = Self {
            db,
            db_path,
            attachments_base_dir,
            is_demo,
            active_tab: ActiveTab::Library,
            reader_tabs: Vec::new(),
            settings_open: false,
            left_open: prefs.left_open,
            right_open: prefs.right_open,
            show_menubar: false,
            sidebar_width: prefs.sidebar_width,
            itempane_width: prefs.itempane_width,
            collections_fraction: 0.62,
            library_section_open: true,
            collections_section_open: true,
            tags_section_open: true,
            show_auto_tags: true,
            libraries: Vec::new(),
            library_id: USER_LIBRARY,
            view: LibraryView::MyLibrary,
            collections: Vec::new(),
            expanded_collections: HashSet::new(),
            saved_searches: Vec::new(),
            tags: Vec::new(),
            tag_colors: HashMap::new(),
            tag_filter: Vec::new(),
            tag_search_query: String::new(),
            duplicate_count: 0,
            filter_query: String::new(),
            qmode: prefs.qmode,
            view_mode: prefs.view_mode,
            card_density: prefs.card_density,
            show_card_tags: true,
            show_card_star: true,
            show_card_icons: true,
            show_unread_dots: prefs.show_unread_dots,
            group_by: prefs.group_by,
            sort_levels: prefs.sort_levels,
            collapsed_groups: HashSet::new(),
            visible_columns: vec![
                "title".into(),
                "creator".into(),
                "year".into(),
                "publicationTitle".into(),
                "dateAdded".into(),
                "attachments".into(),
            ],
            column_widths: col_widths,
            items: Vec::new(),
            total_items: 0,
            groups: Vec::new(),
            fulltext_hits: Vec::new(),
            fulltext_total: 0,
            selected_keys: Vec::new(),
            primary_selected: None,
            focus_index: 0,
            expanded_items: HashSet::new(),
            item_children: HashMap::new(),
            selected_detail: None,
            read_keys: HashSet::new(),
            active_itempane_section: "info".into(),
            collapsed_itempane_sections: HashSet::new(),
            editing_note_key: None,
            editing_field: None,
            settings_section: "appearance".into(),
            settings_query: String::new(),
            theme_mode: prefs.theme_mode,
            color_scheme: prefs.color_scheme,
            custom_accent: prefs.custom_accent,
            font_choice: prefs.font_choice,
            base_font_size: prefs.base_font_size,
            cite_engine: prefs.cite_engine,
            cite_style: prefs.cite_style,
            reader_default_zoom: "fit-width".into(),
            reader_appearance: "normal".into(),
            reader_scroll_mode: "vertical".into(),
            reader_spread_mode: "none".into(),
            reader_open_reading_view: false,
            auto_attach_pdfs: true,
            auto_tag: true,
            openurl_resolver: String::new(),
            sync_status: SyncState::Idle,
            open_menu: None,
            open_dialog: None,
            toasts: Vec::new(),
            next_toast_id: 1,
        };

        state.reload_all_sync();
        if let Some(first) = state.items.first().map(|i| i.key.clone()) {
            state.selected_keys = vec![first.clone()];
            state.primary_selected = Some(first.clone());
            state.load_selected_detail_sync();
        }
        Ok(state)
    }

    pub fn db(&self) -> &RusqliteBackend {
        &self.db
    }

    pub fn build_theme_tokens(&self) -> ThemeTokens {
        ThemeTokens::build(
            self.theme_mode,
            self.color_scheme,
            &self.custom_accent,
            self.font_choice,
            self.base_font_size,
        )
    }

    pub fn apply_theme(&mut self, cx: &mut Context<Self>) {
        let tokens = self.build_theme_tokens();
        cx.set_global(tokens);
        self.save_prefs_now();
        cx.notify();
    }

    pub fn save_prefs_now(&self) {
        if self.is_demo {
            return;
        }
        let prefs = PersistedPrefs {
            theme_mode: self.theme_mode,
            color_scheme: self.color_scheme,
            custom_accent: self.custom_accent.clone(),
            font_choice: self.font_choice,
            base_font_size: self.base_font_size,
            view_mode: self.view_mode,
            group_by: self.group_by,
            sort_levels: self.sort_levels.clone(),
            qmode: self.qmode,
            left_open: self.left_open,
            right_open: self.right_open,
            sidebar_width: self.sidebar_width,
            itempane_width: self.itempane_width,
            cite_engine: self.cite_engine,
            cite_style: self.cite_style.clone(),
            card_density: self.card_density,
            show_unread_dots: self.show_unread_dots,
        };
        if let Some(path) = prefs_file_path() {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(&prefs) {
                let _ = std::fs::write(path, json);
            }
        }
    }

    pub fn toast(&mut self, title: impl Into<String>, desc: Option<String>, kind: ToastKind, cx: &mut Context<Self>) {
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        self.toasts.push(ToastMessage {
            id,
            title: title.into(),
            description: desc,
            kind,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        cx.notify();
    }

    pub fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        self.toasts.retain(|t| t.id != id);
        cx.notify();
    }

    pub fn reload_all_sync(&mut self) {
        self.libraries = list_libraries(&self.db, false).unwrap_or_default();
        self.collections = list_collections(&self.db, self.library_id).unwrap_or_default();
        self.saved_searches = list_saved_searches(&self.db)
            .unwrap_or_default()
            .into_iter()
            .map(|s| SavedSearchInfo { key: s.key, name: s.name })
            .collect();
        self.tags = list_tags(&self.db, self.library_id).unwrap_or_default();
        self.tag_colors = get_tag_colors(&self.db)
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.name.clone(), c))
            .collect();
        self.duplicate_count = detect_duplicates(
            &self.db,
            DetectOptions {
                library: Some(self.library_id),
                ..Default::default()
            },
        )
        .map(|g| g.sets.len() as i64)
        .unwrap_or(0);
        self.reload_items_sync();
    }

    pub fn reload_items_sync(&mut self) {
        if self.qmode == QuickSearchMode::Fulltext && !self.filter_query.trim().is_empty() {
            let res = search_items(
                &self.db,
                self.filter_query.trim(),
                SearchOpts {
                    limit: Some(200),
                    offset: Some(0),
                    library: Some(self.library_id),
                    ..Default::default()
                },
            );
            if let Ok(r) = res {
                self.fulltext_total = r.total;
                self.fulltext_hits = r.hits;
            }
            return;
        }

        self.fulltext_hits.clear();
        self.fulltext_total = 0;

        let opts = self.build_list_options(500, 0);
        if let Ok(list) = list_items(&self.db, &opts) {
            self.total_items = list.total;
            self.items = list.items;
        }
        if let Some(by) = self.group_by.api_key() {
            if let Ok(g) = list_item_groups(&self.db, by, opts.dir.as_deref(), &opts) {
                self.groups = g.groups;
            } else {
                self.groups.clear();
            }
        } else {
            self.groups.clear();
        }
    }

    fn build_list_options(&self, limit: i64, offset: i64) -> ListOptions {
        let mut opts = ListOptions {
            library: Some(self.library_id),
            limit: Some(limit),
            offset: Some(offset),
            fields: vec![
                "DOI".into(),
                "url".into(),
                "volume".into(),
                "issue".into(),
                "pages".into(),
                "dateModified".into(),
                "citationKey".into(),
                "language".into(),
                "publisher".into(),
            ],
            include: vec!["creators".into(), "tags".into()],
            ..Default::default()
        };

        match &self.view {
            LibraryView::MyLibrary => {}
            LibraryView::Unfiled => opts.unfiled = true,
            LibraryView::Publications => opts.publications = true,
            LibraryView::Trash => opts.trash = true,
            LibraryView::Duplicates => {}
            LibraryView::Collection(k) => opts.collection = Some(k.clone()),
            LibraryView::SavedSearch(_) => {}
        }

        if let Some(tag) = self.tag_filter.first() {
            opts.tag = Some(tag.clone());
        }
        if !self.filter_query.trim().is_empty() {
            opts.q = Some(self.filter_query.trim().to_owned());
            opts.qmode = self.qmode.db_qmode().map(str::to_owned);
        }
        if let Some(first) = self.sort_levels.first() {
            opts.sort = Some(first.key.clone());
            opts.dir = Some(first.dir.as_str().to_owned());
        }
        if self.sort_levels.len() > 1 {
            let then = self.sort_levels[1..]
                .iter()
                .map(|l| format!("{}:{}", l.key, l.dir.as_str()))
                .collect::<Vec<_>>()
                .join(",");
            opts.then = Some(then);
        }
        opts
    }

    pub fn load_selected_detail_sync(&mut self) {
        if let Some(ref key) = self.primary_selected {
            self.selected_detail = get_item_detail(&self.db, key).ok().flatten();
        } else {
            self.selected_detail = None;
        }
    }

    pub fn set_view(&mut self, view: LibraryView, cx: &mut Context<Self>) {
        self.view = view;
        self.active_tab = ActiveTab::Library;
        self.reload_items_sync();
        if let Some(first) = self.items.first().map(|i| i.key.clone()) {
            self.selected_keys = vec![first.clone()];
            self.primary_selected = Some(first);
            self.focus_index = 0;
        } else {
            self.selected_keys.clear();
            self.primary_selected = None;
        }
        self.load_selected_detail_sync();
        cx.notify();
    }

    pub fn select_item(&mut self, key: String, index: usize, shift: bool, ctrl: bool, cx: &mut Context<Self>) {
        self.read_keys.insert(key.clone());
        if ctrl {
            if let Some(pos) = self.selected_keys.iter().position(|k| k == &key) {
                self.selected_keys.remove(pos);
            } else {
                self.selected_keys.push(key.clone());
            }
            self.primary_selected = self.selected_keys.last().cloned();
        } else if shift && !self.items.is_empty() {
            let lo = self.focus_index.min(index);
            let hi = self.focus_index.max(index).min(self.items.len() - 1);
            self.selected_keys = self.items[lo..=hi].iter().map(|i| i.key.clone()).collect();
            self.primary_selected = Some(key);
        } else {
            self.selected_keys = vec![key.clone()];
            self.primary_selected = Some(key);
        }
        self.focus_index = index;
        self.editing_field = None;
        self.editing_note_key = None;
        self.load_selected_detail_sync();
        cx.notify();
    }

    pub fn is_selected(&self, key: &str) -> bool {
        self.selected_keys.iter().any(|k| k == key)
    }

    pub fn is_unread(&self, item: &ItemSummary) -> bool {
        self.show_unread_dots && !self.read_keys.contains(&item.key)
    }

    pub fn toggle_item_children(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.expanded_items.contains(key) {
            self.expanded_items.remove(key);
        } else {
            self.expanded_items.insert(key.to_owned());
            if !self.item_children.contains_key(key) {
                if let Ok(Some(det)) = get_item_detail(&self.db, key) {
                    self.item_children.insert(key.to_owned(), det.children);
                }
            }
        }
        cx.notify();
    }

    pub fn set_filter_query(&mut self, q: String, cx: &mut Context<Self>) {
        self.filter_query = q;
        self.reload_items_sync();
        cx.notify();
    }

    pub fn set_qmode(&mut self, m: QuickSearchMode, cx: &mut Context<Self>) {
        self.qmode = m;
        self.reload_items_sync();
        self.save_prefs_now();
        cx.notify();
    }

    pub fn set_view_mode(&mut self, m: ViewMode, cx: &mut Context<Self>) {
        self.view_mode = m;
        self.save_prefs_now();
        cx.notify();
    }

    pub fn set_group_by(&mut self, g: GroupBy, cx: &mut Context<Self>) {
        self.group_by = g;
        if let Some(key) = g.api_key() {
            let dir = g.default_dir();
            self.sort_levels.retain(|l| l.key != key);
            self.sort_levels.insert(0, SortLevel { key: key.to_owned(), dir });
            self.sort_levels.truncate(4);
        }
        self.reload_items_sync();
        self.save_prefs_now();
        cx.notify();
    }

    pub fn toggle_tag_filter(&mut self, tag: &str, cx: &mut Context<Self>) {
        if self.tag_filter.iter().any(|t| t == tag) {
            self.tag_filter.retain(|t| t != tag);
        } else {
            self.tag_filter = vec![tag.to_owned()];
        }
        self.reload_items_sync();
        cx.notify();
    }

    pub fn toggle_star(&mut self, key: &str, cx: &mut Context<Self>) {
        let is_starred = self
            .items
            .iter()
            .find(|i| i.key == key)
            .and_then(|i| i.tags.as_ref())
            .map(|ts| ts.iter().any(|t| t.tag == "Starred"))
            .unwrap_or(false);
        let res = if is_starred {
            remove_tags(&self.db, key, &["Starred".into()])
        } else {
            add_tags(&self.db, key, &["Starred".into()])
        };
        if res.is_ok() {
            self.reload_all_sync();
            self.load_selected_detail_sync();
            cx.notify();
        }
    }

    pub fn patch_item_field(&mut self, key: &str, field: &str, value: Value, cx: &mut Context<Self>) {
        let mut patch = Map::new();
        patch.insert(field.to_owned(), value);
        match patch_item(&self.db, key, &patch) {
            Ok(_) => {
                self.reload_items_sync();
                self.load_selected_detail_sync();
                cx.notify();
            }
            Err(e) => {
                self.toast("Could not save field", Some(e.to_string()), ToastKind::Error, cx);
            }
        }
    }

    pub fn add_tag_to_item(&mut self, key: &str, tag: &str, cx: &mut Context<Self>) {
        let clean = tag.trim();
        if clean.is_empty() {
            return;
        }
        if add_tags(&self.db, key, &[clean.to_owned()]).is_ok() {
            self.reload_all_sync();
            self.load_selected_detail_sync();
            cx.notify();
        }
    }

    pub fn remove_tag_from_item(&mut self, key: &str, tag: &str, cx: &mut Context<Self>) {
        if remove_tags(&self.db, key, &[tag.to_owned()]).is_ok() {
            self.reload_all_sync();
            self.load_selected_detail_sync();
            cx.notify();
        }
    }

    pub fn create_new_collection(&mut self, name: &str, parent_key: Option<&str>, cx: &mut Context<Self>) {
        match create_collection(&self.db, name, parent_key, Some(self.library_id), CreateCollectionOptions::default()) {
            Ok(col) => {
                if let Some(pk) = parent_key {
                    self.expanded_collections.insert(pk.to_owned());
                }
                self.reload_all_sync();
                self.toast(format!("Created collection \"{}\"", col.name), None, ToastKind::Success, cx);
            }
            Err(e) => {
                self.toast("Could not create collection", Some(e.to_string()), ToastKind::Error, cx);
            }
        }
    }

    pub fn rename_collection(&mut self, key: &str, name: &str, cx: &mut Context<Self>) {
        let patch = UpdateCollectionPatch {
            name: Some(name.to_owned()),
            parent_key: None,
        };
        if update_collection(&self.db, key, patch).is_ok() {
            self.reload_all_sync();
            cx.notify();
        }
    }

    pub fn delete_collection(&mut self, key: &str, cx: &mut Context<Self>) {
        if delete_collection(&self.db, key).is_ok() {
            if self.view == LibraryView::Collection(key.to_owned()) {
                self.view = LibraryView::MyLibrary;
            }
            self.reload_all_sync();
            self.toast("Deleted collection", None, ToastKind::Success, cx);
        }
    }

    pub fn create_new_item(&mut self, item_type: &str, title: &str, cx: &mut Context<Self>) {
        let mut map = Map::new();
        map.insert("itemType".into(), json!(item_type));
        map.insert("title".into(), json!(if title.trim().is_empty() { "Untitled" } else { title.trim() }));
        match create_item(&self.db, &map, Some(self.library_id), CreateItemOptions::default()) {
            Ok(det) => {
                let key = det.data.get("key").and_then(Value::as_str).unwrap_or("").to_owned();
                if let LibraryView::Collection(ref col_key) = self.view {
                    let _ = zn_db::db::collections::add_items_to_collection(&self.db, col_key, &[key.clone()]);
                }
                self.reload_all_sync();
                if !key.is_empty() {
                    self.selected_keys = vec![key.clone()];
                    self.primary_selected = Some(key);
                    self.load_selected_detail_sync();
                }
                self.toast("Created item", None, ToastKind::Success, cx);
            }
            Err(e) => {
                self.toast("Could not create item", Some(e.to_string()), ToastKind::Error, cx);
            }
        }
    }

    pub fn create_child_note(&mut self, parent_key: &str, cx: &mut Context<Self>) {
        let mut map = Map::new();
        map.insert("itemType".into(), json!("note"));
        map.insert("parentItem".into(), json!(parent_key));
        map.insert("note".into(), json!("<div data-schema-version=\"9\"><p></p></div>"));
        if let Ok(det) = create_item(&self.db, &map, Some(self.library_id), CreateItemOptions::default()) {
            if let Some(nk) = det.data.get("key").and_then(Value::as_str) {
                self.editing_note_key = Some(nk.to_owned());
            }
            self.reload_items_sync();
            self.load_selected_detail_sync();
            cx.notify();
        }
    }

    pub fn save_note_markdown(&mut self, note_key: &str, markdown: &str, cx: &mut Context<Self>) {
        let html = format!("<div data-schema-version=\"9\">{}</div>", zn_notes::markdown_to_html(markdown));
        self.patch_item_field(note_key, "note", Value::String(html), cx);
        self.toast("Note saved", None, ToastKind::Success, cx);
    }

    pub fn set_items_deleted(&mut self, keys: &[String], deleted: bool, cx: &mut Context<Self>) {
        let mut patch = Map::new();
        patch.insert("deleted".into(), json!(deleted));
        for k in keys {
            let _ = patch_item(&self.db, k, &patch);
        }
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.toast(
            if deleted { "Moved to Trash" } else { "Restored from Trash" },
            Some(format!("{} item(s)", keys.len())),
            ToastKind::Success,
            cx,
        );
    }

    pub fn empty_trash(&mut self, cx: &mut Context<Self>) {
        match trashed_keys(&self.db, None, self.library_id, zn_ops::maintenance::now_ms())
            .and_then(|keys| erase_items(&self.db, &keys, None))
        {
            Ok(res) => {
                self.reload_all_sync();
                self.load_selected_detail_sync();
                self.toast(
                    format!("Permanently deleted {} item(s)", res.erased),
                    None,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(e) => {
                self.toast("Could not empty Trash", Some(e.to_string()), ToastKind::Error, cx);
            }
        }
    }

    pub fn set_tag_color(&mut self, tag: &str, color: Option<&str>, cx: &mut Context<Self>) {
        let mut list: Vec<TagColor> = self.tag_colors.values().cloned().collect();
        list.retain(|c| c.name != tag);
        if let Some(hex) = color {
            let pos = list.len();
            list.push(TagColor {
                name: tag.to_owned(),
                color: hex.to_owned(),
                position: pos,
            });
        }
        if let Ok(val) = serde_json::to_value(&list) {
            if set_tag_colors(&self.db, &val).is_ok() {
                self.reload_all_sync();
                cx.notify();
            }
        }
    }

    pub fn open_attachment_tab(&mut self, att_key: &str, title: &str, item_key: &str, cx: &mut Context<Self>) {
        if self.reader_tabs.iter().any(|t| t.id == att_key) {
            self.active_tab = ActiveTab::Reader(att_key.to_owned());
            cx.notify();
            return;
        }
        let att = get_attachment_with_base(&self.db, att_key, self.attachments_base_dir.as_deref())
            .ok()
            .flatten();
        let file_path = att.as_ref().and_then(|a| a.path.clone()).or_else(find_sample_pdf);
        let content_type = att
            .and_then(|a| a.content_type)
            .unwrap_or_else(|| "application/pdf".into());
        self.reader_tabs.push(ReaderTabInfo {
            id: att_key.to_owned(),
            item_key: item_key.to_owned(),
            title: title.to_owned(),
            file_path,
            content_type,
        });
        self.active_tab = ActiveTab::Reader(att_key.to_owned());
        cx.notify();
    }

    pub fn close_reader_tab(&mut self, att_key: &str, cx: &mut Context<Self>) {
        self.reader_tabs.retain(|t| t.id != att_key);
        if self.active_tab == ActiveTab::Reader(att_key.to_owned()) {
            self.active_tab = ActiveTab::Library;
        }
        cx.notify();
    }

    pub fn open_settings(&mut self, section: Option<&str>, cx: &mut Context<Self>) {
        self.settings_open = true;
        if let Some(s) = section {
            self.settings_section = s.to_owned();
        }
        self.active_tab = ActiveTab::Settings;
        cx.notify();
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = false;
        if self.active_tab == ActiveTab::Settings {
            self.active_tab = ActiveTab::Library;
        }
        cx.notify();
    }

    pub fn copy_citation(&mut self, key: &str, bibliography: bool, cx: &mut Context<Self>) {
        let text = if let Ok(Some(det)) = get_item_detail(&self.db, key) {
            format_quick_citation(&det, bibliography)
        } else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.toast(
            if bibliography { "Copied bibliography" } else { "Copied citation" },
            Some(text),
            ToastKind::Success,
            cx,
        );
    }

    pub fn open_popup_menu(&mut self, position: Point<Pixels>, width: f32, items: Vec<PopupMenuItem>, cx: &mut Context<Self>) {
        self.open_menu = Some(OpenMenu { position, width, items });
        cx.notify();
    }

    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.open_menu.take().is_some() {
            cx.notify();
        }
    }

    pub fn run_menu_action(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        self.open_menu = None;
        match action {
            MenuAction::SetQuickSearchMode(m) => self.set_qmode(m, cx),
            MenuAction::SetGroupBy(g) => self.set_group_by(g, cx),
            MenuAction::SetSortLevel { index, key, dir } => {
                if index < self.sort_levels.len() {
                    self.sort_levels[index] = SortLevel { key, dir };
                } else {
                    self.sort_levels.push(SortLevel { key, dir });
                }
                self.reload_items_sync();
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::AddSortLevel { key } => {
                if self.sort_levels.len() < 4 && !self.sort_levels.iter().any(|l| l.key == key) {
                    let dir = SortLevel::default_dir_for(&key);
                    self.sort_levels.push(SortLevel { key, dir });
                    self.reload_items_sync();
                    self.save_prefs_now();
                    cx.notify();
                }
            }
            MenuAction::RemoveSortLevel { index } => {
                if self.sort_levels.len() > 1 && index < self.sort_levels.len() {
                    self.sort_levels.remove(index);
                    self.reload_items_sync();
                    self.save_prefs_now();
                    cx.notify();
                }
            }
            MenuAction::ToggleColumn(col) => {
                if col != "title" {
                    if let Some(pos) = self.visible_columns.iter().position(|c| c == &col) {
                        self.visible_columns.remove(pos);
                    } else {
                        self.visible_columns.push(col);
                    }
                    cx.notify();
                }
            }
            MenuAction::RestoreColumnOrder => {
                self.visible_columns = vec![
                    "title".into(),
                    "creator".into(),
                    "year".into(),
                    "publicationTitle".into(),
                    "dateAdded".into(),
                    "attachments".into(),
                ];
                cx.notify();
            }
            MenuAction::OpenNewItemDialog(ty) => {
                self.open_dialog = Some(ActiveDialog::NewItem { item_type: ty });
                cx.notify();
            }
            MenuAction::OpenAddByIdentifierDialog => {
                self.open_dialog = Some(ActiveDialog::AddByIdentifier);
                cx.notify();
            }
            MenuAction::OpenNewCollectionDialog(parent) => {
                self.open_dialog = Some(ActiveDialog::NewCollection {
                    parent_key: parent,
                    initial: String::new(),
                });
                cx.notify();
            }
            MenuAction::OpenRenameCollectionDialog { key, current } => {
                self.open_dialog = Some(ActiveDialog::RenameCollection { key, current });
                cx.notify();
            }
            MenuAction::ConfirmDeleteCollection { key, name } => {
                self.open_dialog = Some(ActiveDialog::ConfirmDeleteCollection { key, name });
                cx.notify();
            }
            MenuAction::ConfirmEmptyTrash => {
                let trash_opts = ListOptions {
                    library: Some(self.library_id),
                    trash: true,
                    limit: Some(1),
                    ..Default::default()
                };
                let count = list_items(&self.db, &trash_opts).map(|l| l.total).unwrap_or(0);
                if count == 0 {
                    self.toast("The Trash is empty", None, ToastKind::Info, cx);
                } else {
                    self.open_dialog = Some(ActiveDialog::ConfirmEmptyTrash { count });
                    cx.notify();
                }
            }
            MenuAction::ToggleShowAutoTags => {
                self.show_auto_tags = !self.show_auto_tags;
                cx.notify();
            }
            MenuAction::ClearTagFilter => {
                self.tag_filter.clear();
                self.reload_items_sync();
                cx.notify();
            }
            MenuAction::OpenTagColorPicker(tag) => {
                self.open_dialog = Some(ActiveDialog::TagColorPicker { tag });
                cx.notify();
            }
            MenuAction::ConfirmDeleteTag(tag) => {
                self.open_dialog = Some(ActiveDialog::ConfirmDeleteTag { tag });
                cx.notify();
            }
            MenuAction::CopyCitation(k) => self.copy_citation(&k, false, cx),
            MenuAction::CopyBibliography(k) => self.copy_citation(&k, true, cx),
            MenuAction::CopyDoi(doi) => {
                cx.write_to_clipboard(ClipboardItem::new_string(doi.clone()));
                self.toast("Copied DOI", Some(doi), ToastKind::Success, cx);
            }
            MenuAction::ToggleStar(k) => self.toggle_star(&k, cx),
            MenuAction::MoveItemsToTrash(keys) => self.set_items_deleted(&keys, true, cx),
            MenuAction::RestoreItems(keys) => self.set_items_deleted(&keys, false, cx),
            MenuAction::OpenItemPrimary(k) => {
                if let Some(item) = self.items.iter().find(|i| i.key == k).cloned() {
                    if let Some(att) = item.primary_attachment {
                        self.open_attachment_tab(&att.key, &item.title, &item.key, cx);
                    }
                }
            }
            MenuAction::OpenSettingsSection(sec) => self.open_settings(Some(&sec), cx),
            MenuAction::SetThemeMode(m) => {
                self.theme_mode = m;
                self.apply_theme(cx);
            }
            MenuAction::ToggleLeftSidebar => {
                self.left_open = !self.left_open;
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::ToggleRightPane => {
                self.right_open = !self.right_open;
                self.save_prefs_now();
                cx.notify();
            }
            MenuAction::ToggleMenubar => {
                self.show_menubar = !self.show_menubar;
                cx.notify();
            }
            MenuAction::SyncNow => {
                self.sync_status = SyncState::Synced("Up to date".into());
                self.reload_all_sync();
                self.toast("Library synced", None, ToastKind::Success, cx);
            }
            MenuAction::Noop => {
                cx.notify();
            }
        }
    }
}

fn format_quick_citation(det: &ItemDetail, bibliography: bool) -> String {
    let title = det.data.get("title").and_then(Value::as_str).unwrap_or("Untitled");
    let date = det.data.get("date").and_then(Value::as_str).unwrap_or("");
    let year: String = date.chars().take(4).collect();
    let pub_title = det
        .data
        .get("publicationTitle")
        .or_else(|| det.data.get("bookTitle"))
        .or_else(|| det.data.get("publisher"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let creators: Vec<String> = det
        .data
        .get("creators")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    c.get("lastName")
                        .or_else(|| c.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();

    if !bibliography {
        let lead = match creators.len() {
            0 => title.chars().take(24).collect::<String>(),
            1 => creators[0].clone(),
            2 => format!("{} & {}", creators[0], creators[1]),
            _ => format!("{} et al.", creators[0]),
        };
        if year.is_empty() {
            format!("({lead})")
        } else {
            format!("({lead}, {year})")
        }
    } else {
        let auth = if creators.is_empty() {
            String::new()
        } else {
            format!("{}. ", creators.join(", "))
        };
        let yr = if year.is_empty() { String::new() } else { format!("({year}). ") };
        let venue = if pub_title.is_empty() { String::new() } else { format!(" {pub_title}.") };
        format!("{auth}{yr}{title}.{venue}")
    }
}

fn default_user_db_path() -> Option<PathBuf> {
    if let Ok(env) = std::env::var("ZN_DB") {
        if !env.trim().is_empty() {
            return Some(PathBuf::from(env));
        }
    }
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        return Some(PathBuf::from(appdata).join("zotero-next").join("library.sqlite"));
    }
    None
}

fn prefs_file_path() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        return Some(PathBuf::from(appdata).join("zotero-next-gpui-rs").join("prefs.json"));
    }
    None
}

fn load_prefs() -> PersistedPrefs {
    let Some(path) = prefs_file_path() else {
        return PersistedPrefs::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn find_sample_pdf() -> Option<String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent()?.parent()?.parent()?;
    let candidates = [
        repo_root.join("core").join("test").join("fixtures").join("sample.pdf"),
        repo_root.join("gpui-ui").join("test").join("fixtures").join("sample.pdf"),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c.to_string_lossy().into_owned());
        }
    }
    None
}
