use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{ClipboardItem, Context, Pixels, Point};
use serde_json::{Map, Value, json};
use zn_cite_runtime::{CiteOutputFormat, CiteRuntime, CiteRuntimeEngine};
use zn_services::{ServiceEvent, ServicesManager};
use zn_wasm_runtime::{ContributionKind, PluginHostRuntime, TranslatorCatalog};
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
use zn_ops::maintenance::{erase_items, trashed_keys};
use zn_search::{
    search::fts::{SearchHit, SearchOpts, search_items},
    searches::{
        store::{
            SystemClock, create_saved_search, delete_saved_search, list_saved_searches,
            update_saved_search,
        },
        types::MatchMode,
    },
};
use zn_ui_theme::tokens::{ColorSchemeId, FontChoice, ThemeMode, ThemeTokens};

use crate::collection_style::{
    CollectionGroupKey, CollectionSortKey, CollectionStyleStore, collection_style_path,
    palette_name,
};
use crate::demo::seed_demo_library;
use crate::types::*;

pub struct AppState {
    db: RusqliteBackend,
    pub db_path: String,
    pub attachments_base_dir: Option<String>,
    pub is_demo: bool,
    cite_runtime: Arc<CiteRuntime>,
    translators: TranslatorCatalog,
    plugin_host: PluginHostRuntime,
    services: ServicesManager,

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
    pub collection_styles: CollectionStyleStore,
    pub saved_searches: Vec<SavedSearchInfo>,
    pub saved_search_defs: Vec<SavedSearchDef>,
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
    pub show_card_abstract: bool,
    pub show_card_venue: bool,
    pub show_card_doi: bool,
    pub show_card_citekey: bool,
    pub show_card_actions: bool,
    pub show_unread_dots: bool,
    pub group_by: GroupBy,
    pub sort_levels: Vec<SortLevel>,
    pub collapsed_groups: HashSet<String>,
    pub visible_columns: Vec<String>,
    pub column_widths: HashMap<String, f32>,
    pub pending_reader_jump: Option<(String, usize, Option<String>)>,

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
    pub plugins: PluginUiRegistry,
    pub service_status: ServiceStatus,
    pub duplicate_groups: Vec<DuplicateGroupUi>,
    pub cite_preview_text: String,
    pub pending_drag_out: Option<(String, String)>,

    // Overlays
    pub open_menu: Option<OpenMenu>,
    pub open_dialog: Option<ActiveDialog>,
    pub toasts: Vec<ToastMessage>,
    next_toast_id: u64,
    export_collection_key: Option<String>,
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
        let collection_styles = CollectionStyleStore::load(collection_style_path(is_demo));
        let mut col_widths = default_column_widths();
        for (k, v) in prefs.column_widths {
            col_widths.insert(k, v);
        }
        let visible_columns = if prefs.visible_columns.is_empty() {
            default_visible_columns()
        } else {
            prefs.visible_columns
        };

        let cite_runtime = Arc::new(CiteRuntime::new());
        let translators = TranslatorCatalog::discover();
        let plugin_host = PluginHostRuntime::discover();
        let mut services = ServicesManager::new();
        let connector_db = if is_demo { None } else { Some(db_path.clone()) };
        let _ = services.start_default(connector_db);
        let svc_st = services.status();
        let citeproc_ready = cite_runtime.citeproc_available();
        let translator_count = translators.count();

        let mut state = Self {
            db,
            db_path,
            attachments_base_dir,
            is_demo,
            cite_runtime,
            translators,
            plugin_host,
            services,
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
            collection_styles,
            saved_searches: Vec::new(),
            saved_search_defs: Vec::new(),
            tags: Vec::new(),
            tag_colors: HashMap::new(),
            tag_filter: Vec::new(),
            tag_search_query: String::new(),
            duplicate_count: 0,
            filter_query: String::new(),
            qmode: prefs.qmode,
            view_mode: prefs.view_mode,
            card_density: prefs.card_density,
            show_card_tags: prefs.show_card_tags,
            show_card_star: prefs.show_card_star,
            show_card_icons: prefs.show_card_icons,
            show_card_abstract: prefs.show_card_abstract,
            show_card_venue: prefs.show_card_venue,
            show_card_doi: prefs.show_card_doi,
            show_card_citekey: prefs.show_card_citekey,
            show_card_actions: prefs.show_card_actions,
            show_unread_dots: prefs.show_unread_dots,
            group_by: prefs.group_by,
            sort_levels: prefs.sort_levels,
            collapsed_groups: HashSet::new(),
            visible_columns,
            column_widths: col_widths,
            pending_reader_jump: None,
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
            plugins: PluginUiRegistry::default(),
            service_status: ServiceStatus {
                connector_running: svc_st.running,
                connector_port: svc_st.port.unwrap_or(23119),
                mcp_enabled: svc_st.running,
                translator_count,
                citeproc_ready,
                wasmtime_ready: true,
                zotero_username: None,
                webdav_url: None,
            },
            duplicate_groups: Vec::new(),
            cite_preview_text: String::new(),
            pending_drag_out: None,
            open_menu: None,
            open_dialog: None,
            toasts: Vec::new(),
            next_toast_id: 1,
            export_collection_key: None,
        };

        state.sync_plugins_ui();
        state.reload_all_sync();
        if let Some(first) = state.items.first().map(|i| i.key.clone()) {
            state.selected_keys = vec![first.clone()];
            state.primary_selected = Some(first.clone());
            state.load_selected_detail_sync();
        }
        state.refresh_cite_preview();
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
            show_card_tags: self.show_card_tags,
            show_card_star: self.show_card_star,
            show_card_icons: self.show_card_icons,
            show_card_abstract: self.show_card_abstract,
            show_card_venue: self.show_card_venue,
            show_card_doi: self.show_card_doi,
            show_card_citekey: self.show_card_citekey,
            show_card_actions: self.show_card_actions,
            visible_columns: self.visible_columns.clone(),
            column_widths: self.column_widths.clone(),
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
        if self
            .collection_styles
            .sync_stamps(&self.collections, zn_ops::maintenance::now_ms())
        {
            let _ = self.collection_styles.save_atomic();
        }
        let db_searches: Vec<SavedSearchDef> = list_saved_searches(&self.db)
            .unwrap_or_default()
            .into_iter()
            .map(saved_search_from_db)
            .collect();
        // Preserve any in-memory-only fallback defs whose keys aren't in SQLite yet
        let db_keys: HashSet<String> = db_searches.iter().map(|s| s.key.clone()).collect();
        let mut merged = db_searches;
        for existing in &self.saved_search_defs {
            if !db_keys.contains(&existing.key) && existing.key.starts_with("MEM") {
                merged.push(existing.clone());
            }
        }
        self.saved_search_defs = merged;
        self.saved_searches = self
            .saved_search_defs
            .iter()
            .map(|s| SavedSearchInfo {
                key: s.key.clone(),
                name: s.name.clone(),
            })
            .collect();
        self.tags = list_tags(&self.db, self.library_id).unwrap_or_default();
        self.tag_colors = get_tag_colors(&self.db)
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.name.clone(), c))
            .collect();
        let dup_sets = zn_services::detect_duplicate_sets(&self.db, Some(self.library_id)).unwrap_or_default();
        self.duplicate_count = dup_sets.len() as i64;
        self.duplicate_groups = dup_sets
            .into_iter()
            .map(|d| DuplicateGroupUi {
                id: d.id,
                keys: d.keys,
                title: d.title,
                reason: d.reason,
            })
            .collect();
        self.reload_items_sync();
    }

    pub fn refresh_items(&mut self) {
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

        let active_saved_search = match &self.view {
            LibraryView::SavedSearch(key) => self
                .saved_search_defs
                .iter()
                .find(|s| &s.key == key)
                .cloned(),
            _ => None,
        };
        let needs_client_filter = active_saved_search.is_some() || self.tag_filter.len() > 1;
        let fetch_limit = if needs_client_filter { 2000 } else { 500 };

        let opts = self.build_list_options(fetch_limit, 0);
        if let Ok(list) = list_items(&self.db, &opts) {
            let mut items = list.items;
            if let Some(ref def) = active_saved_search {
                items = evaluate_saved_search(def, &items);
            }
            if self.tag_filter.len() > 1 {
                items.retain(|it| {
                    let Some(tags) = it.tags.as_ref() else {
                        return false;
                    };
                    self.tag_filter
                        .iter()
                        .all(|want| tags.iter().any(|t| t.tag == *want))
                });
            }
            if needs_client_filter {
                self.total_items = items.len() as i64;
                self.items = items;
                self.groups = compute_groups_from_items(&self.items, self.group_by);
                return;
            }
            self.total_items = list.total;
            self.items = items;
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
                "abstractNote".into(),
                "extra".into(),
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
        if let Some(pos) = self.tag_filter.iter().position(|t| t == tag) {
            self.tag_filter.remove(pos);
        } else {
            self.tag_filter.push(tag.to_owned());
        }
        self.reload_items_sync();
        cx.notify();
    }

    pub fn remove_tag_filter(&mut self, tag: &str, cx: &mut Context<Self>) {
        let before = self.tag_filter.len();
        self.tag_filter.retain(|t| t != tag);
        if self.tag_filter.len() != before {
            self.reload_items_sync();
            cx.notify();
        }
    }

    pub fn rename_tag(&mut self, old: &str, new: &str, cx: &mut Context<Self>) {
        let clean = new.trim();
        if clean.is_empty() || clean == old {
            return;
        }
        let keys = self.item_keys_with_tag(old);
        for k in &keys {
            let _ = add_tags(&self.db, k, &[clean.to_owned()]);
            let _ = remove_tags(&self.db, k, &[old.to_owned()]);
        }
        if let Some(old_color) = self.tag_colors.get(old).cloned() {
            let mut list: Vec<TagColor> = self.tag_colors.values().cloned().collect();
            list.retain(|c| c.name != old);
            if !list.iter().any(|c| c.name == clean) {
                let insert_pos = old_color.position.min(list.len());
                list.insert(
                    insert_pos,
                    TagColor {
                        name: clean.to_owned(),
                        color: old_color.color,
                        position: insert_pos,
                    },
                );
            }
            if let Ok(val) = serde_json::to_value(&list) {
                let _ = set_tag_colors(&self.db, &val);
            }
        }
        let mut updated_filter = Vec::with_capacity(self.tag_filter.len());
        for t in &self.tag_filter {
            let next = if t == old { clean.to_owned() } else { t.clone() };
            if !updated_filter.contains(&next) {
                updated_filter.push(next);
            }
        }
        self.tag_filter = updated_filter;
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.toast(
            format!("Renamed tag \"{old}\" to \"{clean}\""),
            Some(format!("Updated {} item(s)", keys.len())),
            ToastKind::Success,
            cx,
        );
    }

    pub fn merge_tag(&mut self, source: &str, target: &str, cx: &mut Context<Self>) {
        let clean = target.trim();
        if clean.is_empty() || clean == source {
            return;
        }
        let keys = self.item_keys_with_tag(source);
        for k in &keys {
            let _ = add_tags(&self.db, k, &[clean.to_owned()]);
            let _ = remove_tags(&self.db, k, &[source.to_owned()]);
        }
        if self.tag_colors.contains_key(source) {
            let mut list: Vec<TagColor> = self.tag_colors.values().cloned().collect();
            list.retain(|c| c.name != source);
            if let Ok(val) = serde_json::to_value(&list) {
                let _ = set_tag_colors(&self.db, &val);
            }
        }
        let had_source = self.tag_filter.iter().any(|t| t == source);
        self.tag_filter.retain(|t| t != source);
        if had_source && !self.tag_filter.iter().any(|t| t == clean) {
            self.tag_filter.push(clean.to_owned());
        }
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.toast(
            format!("Merged \"{source}\" into \"{clean}\""),
            Some(format!("Updated {} item(s)", keys.len())),
            ToastKind::Success,
            cx,
        );
    }

    pub fn delete_tag(&mut self, tag: &str, cx: &mut Context<Self>) {
        let keys = self.item_keys_with_tag(tag);
        for k in &keys {
            let _ = remove_tags(&self.db, k, &[tag.to_owned()]);
        }
        self.tag_filter.retain(|t| t != tag);
        if self.tag_colors.contains_key(tag) {
            let mut list: Vec<TagColor> = self.tag_colors.values().cloned().collect();
            list.retain(|c| c.name != tag);
            if let Ok(val) = serde_json::to_value(&list) {
                let _ = set_tag_colors(&self.db, &val);
            }
        }
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.toast(
            format!("Deleted tag \"{tag}\""),
            Some(format!("Removed from {} item(s)", keys.len())),
            ToastKind::Success,
            cx,
        );
    }

    pub fn assign_color_tag_by_slot(
        &mut self,
        slot_1_to_9: usize,
        item_keys: &[String],
        cx: &mut Context<Self>,
    ) {
        if !(1..=9).contains(&slot_1_to_9) || item_keys.is_empty() {
            return;
        }
        let pos = slot_1_to_9 - 1;
        let Some(tag_name) = self
            .tag_colors
            .values()
            .find(|c| c.position == pos)
            .map(|c| c.name.clone())
        else {
            self.toast(
                format!("No coloured tag in slot {slot_1_to_9}"),
                Some("Right-click a tag and choose Assign Colour to map slots 1–9.".into()),
                ToastKind::Info,
                cx,
            );
            return;
        };
        let all_have = item_keys.iter().all(|k| {
            get_item_detail(&self.db, k)
                .ok()
                .flatten()
                .is_some_and(|d| d.tags.iter().any(|t| t.tag == tag_name))
        });
        for k in item_keys {
            if all_have {
                let _ = remove_tags(&self.db, k, &[tag_name.clone()]);
            } else {
                let _ = add_tags(&self.db, k, &[tag_name.clone()]);
            }
        }
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.toast(
            if all_have {
                format!("Removed #{tag_name}")
            } else {
                format!("Tagged with #{tag_name}")
            },
            Some(format!("Slot {slot_1_to_9} · {} item(s)", item_keys.len())),
            ToastKind::Success,
            cx,
        );
    }

    fn item_keys_with_tag(&self, tag: &str) -> Vec<String> {
        let opts = ListOptions {
            library: Some(self.library_id),
            tag: Some(tag.to_owned()),
            limit: Some(5000),
            offset: Some(0),
            ..Default::default()
        };
        list_items(&self.db, &opts)
            .map(|l| l.items.into_iter().map(|i| i.key).collect())
            .unwrap_or_default()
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
            self.collection_styles.forget(key);
            let _ = self.collection_styles.save_atomic();
            if self.view == LibraryView::Collection(key.to_owned()) {
                self.view = LibraryView::MyLibrary;
            }
            self.reload_all_sync();
            self.toast("Deleted collection", None, ToastKind::Success, cx);
        }
    }

    pub fn delete_collection_and_items(&mut self, key: &str, cx: &mut Context<Self>) {
        // Collect this collection and all its descendants
        let mut target_cols = HashSet::new();
        target_cols.insert(key.to_owned());
        let mut changed = true;
        while changed {
            changed = false;
            for c in &self.collections {
                if let Some(ref pk) = c.parent_key {
                    if target_cols.contains(pk) && target_cols.insert(c.key.clone()) {
                        changed = true;
                    }
                }
            }
        }

        let mut item_keys = HashSet::new();
        for ck in &target_cols {
            let opts = ListOptions {
                library: Some(self.library_id),
                collection: Some(ck.clone()),
                limit: Some(5000),
                offset: Some(0),
                ..Default::default()
            };
            if let Ok(list) = list_items(&self.db, &opts) {
                for it in list.items {
                    item_keys.insert(it.key);
                }
            }
        }

        let mut patch = Map::new();
        patch.insert("deleted".into(), json!(true));
        let mut trashed = 0usize;
        for ik in &item_keys {
            if patch_item(&self.db, ik, &patch).is_ok() {
                trashed += 1;
            }
        }

        if delete_collection(&self.db, key).is_ok() {
            for ck in &target_cols {
                self.collection_styles.forget(ck);
            }
            let _ = self.collection_styles.save_atomic();
            if let LibraryView::Collection(ref cur) = self.view {
                if target_cols.contains(cur) {
                    self.view = LibraryView::MyLibrary;
                }
            }
            self.reload_all_sync();
            self.load_selected_detail_sync();
            self.toast(
                "Deleted collection and items",
                Some(format!("Moved {trashed} item(s) to Trash")),
                ToastKind::Success,
                cx,
            );
        }
    }

    pub fn reparent_collection(
        &mut self,
        key: &str,
        new_parent_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(col) = self.collections.iter().find(|c| c.key == key).cloned() else {
            return;
        };
        if col.parent_key.as_deref() == new_parent_key {
            return;
        }
        // Guard against self-parenting or cycles
        if let Some(target_parent) = new_parent_key {
            if target_parent == key || self.is_descendant_collection(key, target_parent) {
                self.toast(
                    "Cannot move collection into itself",
                    None,
                    ToastKind::Error,
                    cx,
                );
                return;
            }
        }
        let patch = UpdateCollectionPatch {
            name: None,
            parent_key: Some(new_parent_key.map(str::to_owned)),
        };
        match update_collection(&self.db, key, patch) {
            Ok(_) => {
                if let Some(pk) = new_parent_key {
                    self.expanded_collections.insert(pk.to_owned());
                }
                let target_label = new_parent_key.and_then(|pk| {
                    self.collections
                        .iter()
                        .find(|c| c.key == pk)
                        .map(|c| c.name.clone())
                });
                self.reload_all_sync();
                let msg = match target_label {
                    Some(pname) => format!("Moved \"{}\" into \"{pname}\"", col.name),
                    None => format!("Moved \"{}\" to top level", col.name),
                };
                self.toast(msg, None, ToastKind::Success, cx);
            }
            Err(e) => {
                self.toast(
                    "Could not move collection",
                    Some(e.to_string()),
                    ToastKind::Error,
                    cx,
                );
            }
        }
    }

    fn is_descendant_collection(&self, ancestor_key: &str, candidate_key: &str) -> bool {
        let mut cur = Some(candidate_key);
        for _ in 0..64 {
            let Some(k) = cur else { return false };
            if k == ancestor_key {
                return true;
            }
            cur = self
                .collections
                .iter()
                .find(|c| c.key == k)
                .and_then(|c| c.parent_key.as_deref());
        }
        false
    }

    pub fn toggle_pin_collection(&mut self, key: &str, cx: &mut Context<Self>) {
        let pinned = self.collection_styles.toggle_pin(key);
        let _ = self.collection_styles.save_atomic();
        let name = self
            .collections
            .iter()
            .find(|c| c.key == key)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Collection".into());
        self.toast(
            if pinned {
                format!("Pinned \"{name}\"")
            } else {
                format!("Unpinned \"{name}\"")
            },
            None,
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_color(&mut self, key: &str, color: Option<&str>, cx: &mut Context<Self>) {
        self.collection_styles.set_color(key, color);
        let _ = self.collection_styles.save_atomic();
        let label = color
            .and_then(palette_name)
            .unwrap_or("Default");
        self.toast(
            format!("Collection colour: {label}"),
            None,
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_icon(&mut self, key: &str, icon: Option<&str>, cx: &mut Context<Self>) {
        self.collection_styles.set_icon(key, icon);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn set_collection_section(
        &mut self,
        key: &str,
        section: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.collection_styles.set_section(key, section);
        let _ = self.collection_styles.save_atomic();
        if let Some(sec) = section {
            if self.collection_styles.group != CollectionGroupKey::Section {
                self.toast(
                    format!("Moved to section \"{sec}\""),
                    Some("Group collections \"By section\" to see it.".into()),
                    ToastKind::Info,
                    cx,
                );
                return;
            }
        }
        cx.notify();
    }

    pub fn create_collection_section(
        &mut self,
        name: &str,
        assign_collection_key: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let clean = name.trim();
        if clean.is_empty() {
            return;
        }
        self.collection_styles.add_section(clean);
        if let Some(k) = assign_collection_key {
            self.collection_styles.set_section(k, Some(clean));
        }
        self.collection_styles.set_group(CollectionGroupKey::Section);
        let _ = self.collection_styles.save_atomic();
        self.toast(
            format!("Created section \"{clean}\""),
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn rename_collection_section(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let clean = to.trim();
        if clean.is_empty() || clean == from {
            return;
        }
        if self.collection_styles.rename_section(from, clean) {
            let _ = self.collection_styles.save_atomic();
            self.toast(
                format!("Renamed section to \"{clean}\""),
                None,
                ToastKind::Success,
                cx,
            );
        } else {
            self.toast(
                format!("A section named \"{clean}\" already exists"),
                None,
                ToastKind::Error,
                cx,
            );
        }
    }

    pub fn delete_collection_section(&mut self, name: &str, cx: &mut Context<Self>) {
        self.collection_styles.delete_section(name);
        let _ = self.collection_styles.save_atomic();
        self.toast(
            format!("Deleted section \"{name}\""),
            Some("Collections moved back to the default group.".into()),
            ToastKind::Info,
            cx,
        );
    }

    pub fn set_collection_sort(&mut self, sort: CollectionSortKey, cx: &mut Context<Self>) {
        self.collection_styles.set_sort(sort);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn set_collection_group(&mut self, group: CollectionGroupKey, cx: &mut Context<Self>) {
        self.collection_styles.set_group(group);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    pub fn toggle_collection_group_collapsed(&mut self, id: &str, cx: &mut Context<Self>) {
        self.collection_styles.toggle_collapsed(id);
        let _ = self.collection_styles.save_atomic();
        cx.notify();
    }

    // ---- Saved Search CRUD & live preview ----

    pub fn saved_search_def(&self, key: &str) -> Option<&SavedSearchDef> {
        self.saved_search_defs.iter().find(|s| s.key == key)
    }

    pub fn preview_saved_search_count(
        &self,
        match_all: bool,
        conditions: &[SavedSearchCondition],
    ) -> usize {
        let active: Vec<SavedSearchCondition> = conditions
            .iter()
            .filter(|c| !c.value.trim().is_empty())
            .cloned()
            .collect();
        if active.is_empty() {
            return 0;
        }
        let opts = ListOptions {
            library: Some(self.library_id),
            limit: Some(2000),
            offset: Some(0),
            fields: vec![
                "DOI".into(),
                "citationKey".into(),
                "abstractNote".into(),
                "extra".into(),
            ],
            include: vec!["creators".into(), "tags".into()],
            ..Default::default()
        };
        let Ok(list) = list_items(&self.db, &opts) else {
            return 0;
        };
        let def = SavedSearchDef {
            key: String::new(),
            name: String::new(),
            match_all,
            conditions: active,
        };
        list.items
            .iter()
            .filter(|it| item_matches_saved_search(it, &def))
            .count()
    }

    pub fn save_saved_search(
        &mut self,
        edit_key: Option<&str>,
        name: &str,
        match_all: bool,
        conditions: Vec<SavedSearchCondition>,
        cx: &mut Context<Self>,
    ) {
        let clean_name = name.trim();
        let final_name = if clean_name.is_empty() {
            "Untitled Saved Search"
        } else {
            clean_name
        };
        let active: Vec<SavedSearchCondition> = conditions
            .into_iter()
            .filter(|c| !c.value.trim().is_empty())
            .map(|mut c| {
                c.value = c.value.trim().to_owned();
                c
            })
            .collect();
        if active.is_empty() {
            self.toast(
                "Add at least one search condition",
                None,
                ToastKind::Error,
                cx,
            );
            return;
        }

        let db_conds: Vec<Value> = active
            .iter()
            .map(|c| {
                json!({
                    "field": c.field,
                    "operator": to_db_search_operator(&c.field, &c.operator),
                    "value": c.value,
                })
            })
            .collect();
        let db_opts = json!({ "match": if match_all { "all" } else { "any" } });
        let clock = SystemClock;

        let saved_key = if let Some(ek) = edit_key {
            if !ek.starts_with("MEM") {
                match update_saved_search(
                    &self.db,
                    ek,
                    &json!({
                        "name": final_name,
                        "conditions": db_conds,
                        "options": db_opts,
                    }),
                    &clock,
                ) {
                    Ok(s) => s.key,
                    Err(_) => {
                        if let Some(d) = self.saved_search_defs.iter_mut().find(|s| s.key == ek) {
                            d.name = final_name.to_owned();
                            d.match_all = match_all;
                            d.conditions = active.clone();
                        }
                        ek.to_owned()
                    }
                }
            } else {
                if let Some(d) = self.saved_search_defs.iter_mut().find(|s| s.key == ek) {
                    d.name = final_name.to_owned();
                    d.match_all = match_all;
                    d.conditions = active.clone();
                }
                ek.to_owned()
            }
        } else {
            match create_saved_search(
                &self.db,
                &json!({
                    "name": final_name,
                    "conditions": db_conds,
                    "options": db_opts,
                }),
                &clock,
            ) {
                Ok(s) => s.key,
                Err(_) => {
                    let key = format!("MEM{:05}", self.saved_search_defs.len() + 1);
                    self.saved_search_defs.push(SavedSearchDef {
                        key: key.clone(),
                        name: final_name.to_owned(),
                        match_all,
                        conditions: active.clone(),
                    });
                    key
                }
            }
        };

        self.reload_all_sync();
        // Ensure exact UI operator names remain intact in memory
        if let Some(d) = self.saved_search_defs.iter_mut().find(|s| s.key == saved_key) {
            d.conditions = active;
            d.match_all = match_all;
            d.name = final_name.to_owned();
        }
        self.set_view(LibraryView::SavedSearch(saved_key), cx);
        self.toast(
            if edit_key.is_some() {
                format!("Updated saved search \"{final_name}\"")
            } else {
                format!("Created saved search \"{final_name}\"")
            },
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn duplicate_saved_search(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(src) = self.saved_search_def(key).cloned() else {
            return;
        };
        let copy_name = format!("{} (Copy)", src.name);
        self.save_saved_search(None, &copy_name, src.match_all, src.conditions, cx);
    }

    pub fn rename_saved_search(&mut self, key: &str, new_name: &str, cx: &mut Context<Self>) {
        let clean = new_name.trim();
        if clean.is_empty() {
            return;
        }
        if !key.starts_with("MEM") {
            let _ = update_saved_search(
                &self.db,
                key,
                &json!({ "name": clean }),
                &SystemClock,
            );
        }
        if let Some(d) = self.saved_search_defs.iter_mut().find(|s| s.key == key) {
            d.name = clean.to_owned();
        }
        self.reload_all_sync();
        self.toast(
            format!("Renamed saved search to \"{clean}\""),
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn delete_saved_search(&mut self, key: &str, cx: &mut Context<Self>) {
        if !key.starts_with("MEM") {
            let _ = delete_saved_search(&self.db, key);
        }
        self.saved_search_defs.retain(|s| s.key != key);
        if self.view == LibraryView::SavedSearch(key.to_owned()) {
            self.view = LibraryView::MyLibrary;
        }
        self.reload_all_sync();
        self.toast("Deleted saved search", None, ToastKind::Success, cx);
    }

    pub fn reset_card_defaults(&mut self, cx: &mut Context<Self>) {
        self.card_density = CardDensity::Comfortable;
        self.show_card_tags = true;
        self.show_card_star = true;
        self.show_card_icons = true;
        self.show_card_abstract = false;
        self.show_card_venue = true;
        self.show_card_doi = false;
        self.show_card_citekey = false;
        self.show_card_actions = true;
        self.show_unread_dots = true;
        self.save_prefs_now();
        cx.notify();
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
        self.set_tag_color_at_slot(tag, color, None, cx);
    }

    pub fn set_tag_color_at_slot(
        &mut self,
        tag: &str,
        color: Option<&str>,
        slot_1_to_9: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let mut list: Vec<TagColor> = self.tag_colors.values().cloned().collect();
        list.sort_by_key(|c| c.position);
        list.retain(|c| c.name != tag);
        if let Some(hex) = color {
            let insert_idx = slot_1_to_9
                .filter(|&s| (1..=9).contains(&s))
                .map(|s| (s - 1).min(list.len()))
                .unwrap_or(list.len());
            list.insert(
                insert_idx,
                TagColor {
                    name: tag.to_owned(),
                    color: hex.to_owned(),
                    position: insert_idx,
                },
            );
            for (i, c) in list.iter_mut().enumerate() {
                c.position = i;
            }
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

    fn cite_runtime_engine(&self) -> CiteRuntimeEngine {
        match self.cite_engine {
            CiteEngine::Citeproc => CiteRuntimeEngine::CiteprocJs,
            CiteEngine::Hayagriva => CiteRuntimeEngine::Hayagriva,
        }
    }

    pub fn refresh_cite_preview(&mut self) {
        let sample: Value = self
            .selected_detail
            .as_ref()
            .map(|d| Value::Object(d.data.clone()))
            .unwrap_or_else(|| {
                json!({
                    "key": "PREVIEW1",
                    "itemType": "journalArticle",
                    "title": "Enhanced recovery after surgery protocols in hepatobiliary and liver transplantation",
                    "creators": [
                        { "creatorType": "author", "firstName": "Jane", "lastName": "Smith" },
                        { "creatorType": "author", "firstName": "Alan B", "lastName": "Jones" }
                    ],
                    "publicationTitle": "New England Journal of Medicine",
                    "volume": "394",
                    "issue": "9",
                    "pages": "812-826",
                    "date": "2026-02-15"
                })
            });
        if let Ok(formatted) = self.cite_runtime.format_items(
            self.cite_runtime_engine(),
            &self.cite_style,
            &[sample],
            CiteOutputFormat::Text,
        ) {
            if !formatted.bibliography.trim().is_empty() {
                self.cite_preview_text = formatted.bibliography;
            }
        }
    }

    pub fn sync_plugins_ui(&mut self) {
        let plugins = self
            .plugin_host
            .list_plugins()
            .into_iter()
            .map(|p| InstalledPluginInfo {
                id: p.id,
                name: p.name,
                version: p.version,
                enabled: p.enabled,
                description: p.description.unwrap_or_default(),
                permissions: p.declared_permissions.capabilities,
                aot_cached: p.aot_cached,
            })
            .collect();
        let mut menus = Vec::new();
        let mut columns = Vec::new();
        let mut sections = Vec::new();
        let mut reader_buttons = Vec::new();
        for c in self.plugin_host.contributions() {
            let label = c.title.clone().unwrap_or_else(|| c.id.clone());
            match c.kind {
                ContributionKind::Menu | ContributionKind::Command => menus.push(PluginMenuEntry {
                    plugin_id: c.plugin_id,
                    id: c.id,
                    label,
                    icon: c.icon,
                    location: c
                        .metadata
                        .get("location")
                        .and_then(Value::as_str)
                        .unwrap_or("tools")
                        .to_owned(),
                }),
                ContributionKind::Column => columns.push(PluginColumnDef {
                    plugin_id: c.plugin_id,
                    id: c.id,
                    label,
                    width: 110.0,
                }),
                ContributionKind::ItemPaneSection => sections.push(PluginSectionDef {
                    plugin_id: c.plugin_id,
                    id: c.id,
                    title: label,
                    body: c
                        .metadata
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or("WASM plugin section ready.")
                        .to_owned(),
                }),
                ContributionKind::ReaderButton => reader_buttons.push(PluginReaderButton {
                    plugin_id: c.plugin_id,
                    id: c.id,
                    label,
                    icon: c.icon.unwrap_or_else(|| "sparkles".into()),
                }),
                _ => {}
            }
        }
        self.plugins = PluginUiRegistry {
            plugins,
            menus,
            columns,
            sections,
            reader_buttons,
        };
    }

    pub fn poll_service_events(&mut self, cx: &mut Context<Self>) {
        let events = self.services.drain_events();
        if events.is_empty() {
            return;
        }
        for ev in events {
            match ev {
                ServiceEvent::ItemsSaved { keys, titles, raw_items } => {
                    // For in-memory demo mode, mirror saved items directly into the open DB
                    if self.is_demo && !raw_items.is_empty() {
                        for item in raw_items {
                            if let Value::Object(mut map) = item {
                                map.entry("itemType".to_owned())
                                    .or_insert_with(|| Value::String("webpage".into()));
                                let _ = create_item(
                                    &self.db,
                                    &map,
                                    Some(self.library_id),
                                    CreateItemOptions::default(),
                                );
                            }
                        }
                    }
                    self.reload_all_sync();
                    let label = titles.first().cloned().unwrap_or_else(|| format!("{} item(s)", keys.len()));
                    self.toast("Saved from Browser Connector", Some(label), ToastKind::Success, cx);
                }
                ServiceEvent::Reveal(req) => {
                    self.active_tab = ActiveTab::Library;
                    let idx = self
                        .items
                        .iter()
                        .position(|i| i.key == req.item_key)
                        .unwrap_or(0);
                    self.select_item(req.item_key.clone(), idx, false, false, cx);
                    if req.open_attachment.is_some() {
                        if let Some(item) = self.items.iter().find(|i| i.key == req.item_key).cloned() {
                            if let Some(att) = item.primary_attachment {
                                self.open_attachment_tab(&att.key, &item.title, &item.key, cx);
                            }
                        }
                    }
                    self.toast("Revealed item", Some(req.item_key), ToastKind::Info, cx);
                }
            }
        }
    }

    pub fn copy_citation(&mut self, key: &str, bibliography: bool, cx: &mut Context<Self>) {
        let Ok(Some(det)) = get_item_detail(&self.db, key) else {
            return;
        };
        let item_val = Value::Object(det.data.clone());
        let text = match self.cite_runtime.format_items(
            self.cite_runtime_engine(),
            &self.cite_style,
            std::slice::from_ref(&item_val),
            CiteOutputFormat::Text,
        ) {
            Ok(f) => {
                let s = if bibliography { f.bibliography } else { f.citation };
                if s.trim().is_empty() {
                    format_quick_citation(&det, bibliography)
                } else {
                    s
                }
            }
            Err(_) => format_quick_citation(&det, bibliography),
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
                    self.save_prefs_now();
                    cx.notify();
                }
            }
            MenuAction::RestoreColumnOrder => {
                self.visible_columns = default_visible_columns();
                self.column_widths = default_column_widths();
                self.save_prefs_now();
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
            MenuAction::OpenImportDialog => {
                self.open_dialog = Some(ActiveDialog::ImportFile);
                cx.notify();
            }
            MenuAction::OpenExportDialog => {
                self.export_collection_key = None;
                self.open_dialog = Some(ActiveDialog::ExportLibrary {
                    scope: if self.selected_keys.len() > 1 {
                        format!("{} selected items", self.selected_keys.len())
                    } else {
                        "Current library".into()
                    },
                });
                cx.notify();
            }
            MenuAction::OpenSavedSearchBuilder => {
                self.open_dialog = Some(ActiveDialog::SavedSearchBuilder);
                cx.notify();
            }
            MenuAction::OpenDuplicateMerge => {
                self.open_dialog = Some(ActiveDialog::DuplicateMerge);
                cx.notify();
            }
            MenuAction::OpenPluginManager => {
                self.open_dialog = Some(ActiveDialog::PluginManager);
                cx.notify();
            }
            MenuAction::OpenZoteroSignIn => {
                self.open_dialog = Some(ActiveDialog::ZoteroSignIn);
                cx.notify();
            }
            MenuAction::FindFullText(k) => {
                self.find_full_text_for_item(&k, cx);
            }
            MenuAction::PinCitekey(k) => {
                self.pin_citekey(&k, cx);
            }
            MenuAction::RunPluginAction { plugin_id, action_id } => {
                self.toast(
                    format!("Plugin action: {action_id}"),
                    Some(format!("Executed on {plugin_id}")),
                    ToastKind::Info,
                    cx,
                );
            }
            MenuAction::TogglePinCollection(key) => self.toggle_pin_collection(&key, cx),
            MenuAction::OpenCollectionStylePicker { key, tab } => {
                self.open_dialog = Some(ActiveDialog::CollectionStylePicker { key, tab });
                cx.notify();
            }
            MenuAction::SetCollectionColor { key, color } => {
                self.set_collection_color(&key, color.as_deref(), cx);
            }
            MenuAction::SetCollectionIcon { key, icon } => {
                self.set_collection_icon(&key, icon.as_deref(), cx);
            }
            MenuAction::SetCollectionSection { key, section } => {
                self.set_collection_section(&key, section.as_deref(), cx);
            }
            MenuAction::OpenNewCollectionSectionDialog(assign_key) => {
                self.open_dialog = Some(ActiveDialog::NewCollectionSection {
                    assign_collection_key: assign_key,
                });
                cx.notify();
            }
            MenuAction::OpenRenameCollectionSectionDialog(name) => {
                self.open_dialog = Some(ActiveDialog::RenameCollectionSection { name });
                cx.notify();
            }
            MenuAction::DeleteCollectionSection(name) => {
                self.delete_collection_section(&name, cx);
            }
            MenuAction::SetCollectionSort(sort) => self.set_collection_sort(sort, cx),
            MenuAction::SetCollectionGroup(group) => self.set_collection_group(group, cx),
            MenuAction::MoveCollectionToTopLevel(key) => {
                self.reparent_collection(&key, None, cx);
            }
            MenuAction::ExportCollection { key, name } => {
                self.export_collection_key = Some(key);
                self.open_dialog = Some(ActiveDialog::ExportLibrary {
                    scope: format!("collection \"{name}\""),
                });
                cx.notify();
            }
            MenuAction::ConfirmDeleteCollectionAndItems { key, name } => {
                self.open_dialog =
                    Some(ActiveDialog::ConfirmDeleteCollectionAndItems { key, name });
                cx.notify();
            }
            MenuAction::EditSavedSearch(key) => {
                self.open_dialog = Some(ActiveDialog::EditSavedSearch { key });
                cx.notify();
            }
            MenuAction::DuplicateSavedSearch(key) => {
                self.duplicate_saved_search(&key, cx);
            }
            MenuAction::OpenRenameSavedSearchDialog { key, current } => {
                self.open_dialog = Some(ActiveDialog::RenameSavedSearch { key, current });
                cx.notify();
            }
            MenuAction::DeleteSavedSearch(key) => {
                self.delete_saved_search(&key, cx);
            }
            MenuAction::OpenRenameTagDialog(tag) => {
                self.open_dialog = Some(ActiveDialog::RenameTag { tag });
                cx.notify();
            }
            MenuAction::OpenMergeTagDialog(tag) => {
                self.open_dialog = Some(ActiveDialog::MergeTag { tag });
                cx.notify();
            }
            MenuAction::RemoveTagColor(tag) => {
                self.set_tag_color(&tag, None, cx);
            }
            MenuAction::OpenShortcutHelp => {
                self.open_dialog = Some(ActiveDialog::ShortcutHelp);
                cx.notify();
            }
            MenuAction::OpenDiagnosticReport => {
                self.open_dialog = Some(ActiveDialog::DiagnosticReport);
                cx.notify();
            }
            MenuAction::OpenFirstRun => {
                self.open_dialog = Some(ActiveDialog::FirstRun);
                cx.notify();
            }
            MenuAction::OpenSyncStatus => {
                self.open_dialog = Some(ActiveDialog::SyncStatus);
                cx.notify();
            }
            MenuAction::Noop => {
                cx.notify();
            }
        }
    }

    pub fn add_items_to_collection(&mut self, keys: &[String], col_key: &str, cx: &mut Context<Self>) {
        let mut added = 0usize;
        for k in keys {
            if let Ok(Some(det)) = get_item_detail(&self.db, k) {
                let mut cols: Vec<String> = det
                    .data
                    .get("collections")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                if !cols.iter().any(|c| c == col_key) {
                    cols.push(col_key.to_owned());
                    let mut patch = Map::new();
                    patch.insert("collections".into(), json!(cols));
                    if patch_item(&self.db, k, &patch).is_ok() {
                        added += 1;
                    }
                }
            }
        }
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.toast(
            format!("Added {added} item(s) to collection"),
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn add_tag_to_items(&mut self, keys: &[String], tag: &str, cx: &mut Context<Self>) {
        let mut count = 0usize;
        for k in keys {
            if add_tags(&self.db, k, &[tag.to_owned()]).is_ok() {
                count += 1;
            }
        }
        self.reload_all_sync();
        self.load_selected_detail_sync();
        self.toast(
            format!("Tagged {count} item(s) with #{tag}"),
            None,
            ToastKind::Success,
            cx,
        );
    }

    pub fn compute_citekey(&self, det: &ItemDetail) -> String {
        self.cite_runtime.generate_citekey(&Value::Object(det.data.clone()))
    }

    pub fn pin_citekey(&mut self, key: &str, cx: &mut Context<Self>) {
        let Ok(Some(det)) = get_item_detail(&self.db, key) else {
            return;
        };
        let citekey = self.compute_citekey(&det);
        let existing = det.data.get("extra").and_then(Value::as_str).unwrap_or("");
        let mut lines: Vec<String> = existing
            .lines()
            .filter(|l| !l.trim_start().starts_with("Citation Key:"))
            .map(str::to_owned)
            .collect();
        lines.insert(0, format!("Citation Key: {citekey}"));
        let new_extra = lines.join("\n");
        self.patch_item_field(key, "extra", Value::String(new_extra), cx);
        self.toast("Pinned Better BibTeX citekey", Some(citekey), ToastKind::Success, cx);
    }

    pub fn format_quick_copy_payload(&self, keys: &[String], bibliography: bool) -> (String, String) {
        let mut items_data: Vec<Value> = Vec::new();
        let mut details = Vec::new();
        for k in keys {
            if let Ok(Some(det)) = get_item_detail(&self.db, k) {
                items_data.push(Value::Object(det.data.clone()));
                details.push(det);
            }
        }
        if items_data.is_empty() {
            return (String::new(), String::new());
        }
        if let (Ok(txt), Ok(htm)) = (
            self.cite_runtime.format_items(
                self.cite_runtime_engine(),
                &self.cite_style,
                &items_data,
                CiteOutputFormat::Text,
            ),
            self.cite_runtime.format_items(
                self.cite_runtime_engine(),
                &self.cite_style,
                &items_data,
                CiteOutputFormat::Html,
            ),
        ) {
            let p = if bibliography { txt.bibliography } else { txt.citation };
            let h = if bibliography { htm.bibliography } else { htm.citation };
            if !p.trim().is_empty() {
                return (p, h);
            }
        }
        let mut plain_parts = Vec::new();
        let mut html_parts = Vec::new();
        for det in &details {
            let s = format_quick_citation(det, bibliography);
            html_parts.push(format!("<div class=\"csl-entry\">{}</div>", html_escape(&s)));
            plain_parts.push(s);
        }
        (plain_parts.join("\n"), html_parts.join("\n"))
    }

    pub fn add_by_identifier_live(&mut self, identifier: &str, cx: &mut Context<Self>) {
        let trimmed = identifier.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        match zn_wasm_runtime::resolve_identifier_online(&trimmed) {
            Ok(Value::Object(mut map)) => {
                map.entry("itemType".to_owned())
                    .or_insert_with(|| Value::String("journalArticle".into()));
                let title = map
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(&trimmed)
                    .to_owned();
                let _ = create_item(
                    &self.db,
                    &map,
                    Some(self.library_id),
                    CreateItemOptions::default(),
                );
                self.reload_all_sync();
                self.toast("Added item by identifier", Some(title), ToastKind::Success, cx);
            }
            _ => {
                self.create_new_item("journalArticle", &trimmed, cx);
            }
        }
    }

    pub fn import_from_path(&mut self, path_str: &str, format_hint: &str, cx: &mut Context<Self>) {
        let p = PathBuf::from(path_str.trim());
        if !p.exists() {
            self.toast("File not found", Some(path_str.to_owned()), ToastKind::Error, cx);
            return;
        }
        let is_sqlite = format_hint == "zotero_sqlite"
            || p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("sqlite")).unwrap_or(false);
        if is_sqlite {
            match zn_services::import_zotero_sqlite(&p, &self.db) {
                Ok(summary) => {
                    self.reload_all_sync();
                    self.toast(
                        format!("Imported {} Zotero item(s)", summary.items),
                        Some(format!("{} collections", summary.collections)),
                        ToastKind::Success,
                        cx,
                    );
                }
                Err(e) => {
                    self.toast("Zotero SQLite import failed", Some(e.to_string()), ToastKind::Error, cx);
                }
            }
            return;
        }
        let Ok(raw) = std::fs::read_to_string(&p) else {
            self.toast("Could not read file", Some(path_str.to_owned()), ToastKind::Error, cx);
            return;
        };
        match zn_wasm_runtime::import_text_auto(&raw) {
            Ok(items) => {
                let mut count = 0usize;
                for item in items {
                    if let Value::Object(mut map) = item {
                        map.entry("itemType".to_owned())
                            .or_insert_with(|| Value::String("journalArticle".into()));
                        if create_item(
                            &self.db,
                            &map,
                            Some(self.library_id),
                            CreateItemOptions::default(),
                        )
                        .is_ok()
                        {
                            count += 1;
                        }
                    }
                }
                self.reload_all_sync();
                self.toast(
                    format!("Imported {count} item(s)"),
                    Some(path_str.to_owned()),
                    ToastKind::Success,
                    cx,
                );
            }
            Err(e) => {
                self.toast("Import failed", Some(e.to_string()), ToastKind::Error, cx);
            }
        }
    }

    pub fn export_to_path(&mut self, dest_path: &str, format: &str, cx: &mut Context<Self>) {
        let keys: Vec<String> = if let Some(col_key) = self.export_collection_key.take() {
            let opts = ListOptions {
                library: Some(self.library_id),
                collection: Some(col_key),
                limit: Some(5000),
                offset: Some(0),
                ..Default::default()
            };
            list_items(&self.db, &opts)
                .map(|l| l.items.into_iter().map(|i| i.key).collect())
                .unwrap_or_default()
        } else if self.selected_keys.len() > 1 {
            self.selected_keys.clone()
        } else {
            self.items.iter().map(|i| i.key.clone()).collect()
        };
        let exported = if format == "betterbibtex" || format == "betterbiblatex" {
            let bbt_fmt = if format == "betterbiblatex" {
                zn_bbt::types::BbtExportFormat::BetterBiblatex
            } else {
                zn_bbt::types::BbtExportFormat::BetterBibtex
            };
            zn_services::export_bibtex_bbt(&self.db, Some(&keys), bbt_fmt)
        } else {
            let mut items: Vec<Value> = Vec::new();
            for k in &keys {
                if let Ok(Some(det)) = get_item_detail(&self.db, k) {
                    items.push(Value::Object(det.data));
                }
            }
            zn_wasm_runtime::export_items(&items, format)
        };
        match exported {
            Ok(content) => {
                if let Err(e) = std::fs::write(dest_path, &content) {
                    self.toast("Could not write export file", Some(e.to_string()), ToastKind::Error, cx);
                } else {
                    self.toast(
                        format!("Exported {} item(s)", keys.len()),
                        Some(dest_path.to_owned()),
                        ToastKind::Success,
                        cx,
                    );
                }
            }
            Err(e) => {
                self.toast("Export failed", Some(e.to_string()), ToastKind::Error, cx);
            }
        }
    }

    pub fn find_full_text_for_item(&mut self, key: &str, cx: &mut Context<Self>) {
        let Ok(Some(det)) = get_item_detail(&self.db, key) else {
            return;
        };
        let doi = det.data.get("DOI").and_then(Value::as_str);
        let title = det.data.get("title").and_then(Value::as_str).unwrap_or("");
        let url = det.data.get("url").and_then(Value::as_str);
        match zn_services::find_open_access_pdf(doi, title, url) {
            Ok(m) => {
                self.toast(
                    format!("Found PDF ({})", m.source),
                    m.pdf_url,
                    ToastKind::Success,
                    cx,
                );
            }
            Err(e) => {
                self.toast("No open-access PDF found", Some(e.to_string()), ToastKind::Info, cx);
            }
        }
    }

    pub fn translator_count(&self) -> usize {
        self.translators.count()
    }

    pub fn trigger_quick_copy_drag(&mut self, keys: &[String], cx: &mut Context<Self>) {
        let payload = self.format_quick_copy_payload(keys, true);
        if !payload.0.is_empty() {
            self.pending_drag_out = Some(payload);
            cx.notify();
        }
    }

    pub fn toggle_plugin_enabled(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        if let Some(p) = self.plugins.plugins.iter_mut().find(|p| p.id == plugin_id) {
            p.enabled = !p.enabled;
            let enabled = p.enabled;
            let name = p.name.clone();
            let _ = self.plugin_host.set_enabled(plugin_id, enabled);
            self.sync_plugins_ui();
            let state_label = if enabled { "enabled" } else { "disabled" };
            self.toast(format!("Plugin {state_label}"), Some(name), ToastKind::Info, cx);
        }
    }

    pub fn merge_duplicates_keep(&mut self, keep_key: &str, drop_keys: &[String], cx: &mut Context<Self>) {
        let to_trash: Vec<String> = drop_keys
            .iter()
            .filter(|k| k.as_str() != keep_key)
            .cloned()
            .collect();
        if !to_trash.is_empty() {
            self.set_items_deleted(&to_trash, true, cx);
            self.toast(
                "Merged duplicate set",
                Some(format!("Kept {keep_key}, trashed {} duplicate(s)", to_trash.len())),
                ToastKind::Success,
                cx,
            );
        }
    }

    pub fn save_pdf_annotation_note(
        &mut self,
        parent_item_key: &str,
        page_index: usize,
        kind: &str,
        color: &str,
        text: &str,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        let mut data = Map::new();
        data.insert("itemType".into(), json!("note"));
        data.insert("parentItem".into(), json!(parent_item_key));
        let note_html = format!(
            "<div data-schema-version=\"9\"><p><strong>[{kind} · p.{} · {color}]</strong> {}</p>{}</div>",
            page_index + 1,
            html_escape(text),
            if comment.trim().is_empty() {
                String::new()
            } else {
                format!("<p>{}</p>", html_escape(comment))
            }
        );
        data.insert("note".into(), json!(note_html));
        let _ = create_item(
            &self.db,
            &data,
            Some(self.library_id),
            CreateItemOptions::default(),
        );
        self.reload_items_sync();
        self.load_selected_detail_sync();
        self.toast("Saved PDF annotation", Some(format!("Page {}", page_index + 1)), ToastKind::Success, cx);
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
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

fn to_db_search_operator(field: &str, op: &str) -> &'static str {
    match op {
        "contains" => "contains",
        "doesNotContain" => "doesNotContain",
        "is" => "is",
        "isNot" => "isNot",
        "startsWith" | "beginsWith" => "beginsWith",
        "greaterThan" | "isAfter" => {
            if matches!(field, "year" | "date" | "dateAdded" | "dateModified") {
                "isAfter"
            } else {
                "contains"
            }
        }
        "lessThan" | "isBefore" => {
            if matches!(field, "year" | "date" | "dateAdded" | "dateModified") {
                "isBefore"
            } else {
                "contains"
            }
        }
        _ => "contains",
    }
}

fn from_db_search_operator(field: &str, op: &str) -> String {
    match op {
        "beginsWith" => "startsWith".into(),
        "isAfter" if field == "year" => "greaterThan".into(),
        "isBefore" if field == "year" => "lessThan".into(),
        other => other.to_owned(),
    }
}

fn saved_search_from_db(s: zn_search::searches::types::SavedSearch) -> SavedSearchDef {
    SavedSearchDef {
        key: s.key,
        name: s.name,
        match_all: s.options.match_mode == MatchMode::All,
        conditions: s
            .conditions
            .into_iter()
            .map(|c| {
                let op = from_db_search_operator(&c.field, c.operator.as_str());
                SavedSearchCondition {
                    field: c.field,
                    operator: op,
                    value: c.value,
                }
            })
            .collect(),
    }
}

/// Evaluate a single saved-search condition against an `ItemSummary`.
/// Supports fields: `title`, `creator`, `tag`, `year`, `publicationTitle`, `itemType`, `DOI`, `abstractNote`, `extra`.
/// Supports operators: `contains`, `doesNotContain`, `is`, `isNot`, `startsWith` (and `beginsWith`),
/// `greaterThan` (and `isAfter`), `lessThan` (and `isBefore`).
pub fn item_matches_condition(item: &ItemSummary, cond: &SavedSearchCondition) -> bool {
    let needle = cond.value.trim();
    if needle.is_empty() {
        return true;
    }
    let needle_low = needle.to_ascii_lowercase();
    let op = cond.operator.as_str();

    // Numeric comparison for year when operator is greaterThan / lessThan / isAfter / isBefore
    if cond.field == "year" {
        let item_year = item.year;
        let target_year = needle.parse::<i64>().ok();
        match op {
            "greaterThan" | "isAfter" => {
                return match (item_year, target_year) {
                    (Some(y), Some(t)) => y > t,
                    _ => false,
                };
            }
            "lessThan" | "isBefore" => {
                return match (item_year, target_year) {
                    (Some(y), Some(t)) => y < t,
                    _ => false,
                };
            }
            "is" => {
                return match (item_year, target_year) {
                    (Some(y), Some(t)) => y == t,
                    _ => false,
                };
            }
            "isNot" => {
                return match (item_year, target_year) {
                    (Some(y), Some(t)) => y != t,
                    (None, Some(_)) => true,
                    _ => false,
                };
            }
            _ => {}
        }
    }

    // Multi-valued fields: tag & creator
    if cond.field == "tag" {
        let tags: Vec<String> = item
            .tags
            .as_ref()
            .map(|ts| ts.iter().map(|t| t.tag.to_ascii_lowercase()).collect())
            .unwrap_or_default();
        return match op {
            "contains" => tags.iter().any(|t| t.contains(&needle_low)),
            "doesNotContain" => !tags.iter().any(|t| t.contains(&needle_low)),
            "is" => tags.iter().any(|t| t == &needle_low),
            "isNot" => !tags.iter().any(|t| t == &needle_low),
            "startsWith" | "beginsWith" => tags.iter().any(|t| t.starts_with(&needle_low)),
            "greaterThan" | "isAfter" => tags.iter().any(|t| t.as_str() > needle_low.as_str()),
            "lessThan" | "isBefore" => tags.iter().any(|t| t.as_str() < needle_low.as_str()),
            _ => tags.iter().any(|t| t.contains(&needle_low)),
        };
    }

    if cond.field == "creator" {
        let mut names: Vec<String> = item
            .creators
            .as_ref()
            .map(|cs| cs.iter().map(|c| c.to_ascii_lowercase()).collect())
            .unwrap_or_default();
        if !item.creators_summary.is_empty() {
            names.push(item.creators_summary.to_ascii_lowercase());
        }
        return match op {
            "contains" => names.iter().any(|c| c.contains(&needle_low)),
            "doesNotContain" => !names.iter().any(|c| c.contains(&needle_low)),
            "is" => names.iter().any(|c| c == &needle_low),
            "isNot" => !names.iter().any(|c| c == &needle_low),
            "startsWith" | "beginsWith" => names.iter().any(|c| c.starts_with(&needle_low)),
            "greaterThan" | "isAfter" => names.iter().any(|c| c.as_str() > needle_low.as_str()),
            "lessThan" | "isBefore" => names.iter().any(|c| c.as_str() < needle_low.as_str()),
            _ => names.iter().any(|c| c.contains(&needle_low)),
        };
    }

    let field_val: String = match cond.field.as_str() {
        "title" => item.title.clone(),
        "year" => item.year.map(|y| y.to_string()).unwrap_or_default(),
        "publicationTitle" | "publication" => item
            .publication
            .clone()
            .or_else(|| {
                item.fields
                    .as_ref()
                    .and_then(|f| f.get("publicationTitle"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default(),
        "itemType" => item.item_type.clone(),
        "DOI" | "doi" => item
            .fields
            .as_ref()
            .and_then(|f| f.get("DOI"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "abstractNote" => item
            .fields
            .as_ref()
            .and_then(|f| f.get("abstractNote"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "extra" => item
            .fields
            .as_ref()
            .and_then(|f| f.get("extra"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        other => item
            .fields
            .as_ref()
            .and_then(|f| f.get(other))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    };
    let hay = field_val.to_ascii_lowercase();

    match op {
        "contains" => hay.contains(&needle_low),
        "doesNotContain" => !hay.contains(&needle_low),
        "is" => hay == needle_low,
        "isNot" => hay != needle_low,
        "startsWith" | "beginsWith" => hay.starts_with(&needle_low),
        "greaterThan" | "isAfter" => {
            if let (Ok(a), Ok(b)) = (hay.parse::<f64>(), needle_low.parse::<f64>()) {
                a > b
            } else {
                !hay.is_empty() && hay.as_str() > needle_low.as_str()
            }
        }
        "lessThan" | "isBefore" => {
            if let (Ok(a), Ok(b)) = (hay.parse::<f64>(), needle_low.parse::<f64>()) {
                a < b
            } else {
                !hay.is_empty() && hay.as_str() < needle_low.as_str()
            }
        }
        _ => hay.contains(&needle_low),
    }
}

/// Evaluate whether an item matches a multi-condition `SavedSearchDef`.
pub fn item_matches_saved_search(item: &ItemSummary, def: &SavedSearchDef) -> bool {
    let active: Vec<&SavedSearchCondition> = def
        .conditions
        .iter()
        .filter(|c| !c.value.trim().is_empty())
        .collect();
    if active.is_empty() {
        return false;
    }
    if def.match_all {
        active.iter().all(|c| item_matches_condition(item, c))
    } else {
        active.iter().any(|c| item_matches_condition(item, c))
    }
}

/// Filter a slice of items by a `SavedSearchDef`.
pub fn evaluate_saved_search(def: &SavedSearchDef, items: &[ItemSummary]) -> Vec<ItemSummary> {
    items
        .iter()
        .filter(|it| item_matches_saved_search(it, def))
        .cloned()
        .collect()
}

fn compute_groups_from_items(items: &[ItemSummary], group_by: GroupBy) -> Vec<ItemGroup> {
    if group_by == GroupBy::None {
        return Vec::new();
    }
    let mut order: Vec<Option<String>> = Vec::new();
    let mut counts: HashMap<Option<String>, i64> = HashMap::new();
    for it in items {
        let key: Option<String> = match group_by {
            GroupBy::None => None,
            GroupBy::Year => it.year.map(|y| y.to_string()),
            GroupBy::ItemType => Some(it.item_type.clone()),
            GroupBy::Publication => it.publication.clone().filter(|s| !s.is_empty()),
            GroupBy::FirstAuthor => {
                let first = it
                    .creators
                    .as_ref()
                    .and_then(|c| c.first())
                    .cloned()
                    .unwrap_or_else(|| it.creators_summary.clone());
                if first.trim().is_empty() {
                    None
                } else {
                    Some(first)
                }
            }
            GroupBy::DateAdded => {
                let d: String = it.date_added.chars().take(10).collect();
                if d.is_empty() { None } else { Some(d) }
            }
            GroupBy::DateModified => it
                .fields
                .as_ref()
                .and_then(|f| f.get("dateModified"))
                .and_then(Value::as_str)
                .map(|s| s.chars().take(10).collect::<String>())
                .filter(|s| !s.is_empty()),
            GroupBy::HasPdf => Some(if it.primary_attachment.is_some() {
                "Has PDF".into()
            } else {
                "No PDF".into()
            }),
            GroupBy::Language => it
                .fields
                .as_ref()
                .and_then(|f| f.get("language"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            GroupBy::Publisher => it
                .fields
                .as_ref()
                .and_then(|f| f.get("publisher"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        };
        if !counts.contains_key(&key) {
            order.push(key.clone());
        }
        *counts.entry(key).or_insert(0) += 1;
    }
    order
        .into_iter()
        .map(|value| {
            let count = counts.get(&value).copied().unwrap_or(0);
            ItemGroup { value, count }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_db::db::items::ItemTag;

    fn sample_items() -> Vec<ItemSummary> {
        let mut f1 = Map::new();
        f1.insert("DOI".into(), json!("10.1038/s41586-024-00001-x"));
        f1.insert("abstractNote".into(), json!("Deep learning for liver transplant outcomes."));
        f1.insert("extra".into(), json!("Citation Key: smith2024deep"));

        let mut f2 = Map::new();
        f2.insert("DOI".into(), json!("10.1126/science.abc123"));
        f2.insert("abstractNote".into(), json!("Climate modeling across Arctic basins."));
        f2.insert("extra".into(), json!("PMID: 99887766"));

        vec![
            ItemSummary {
                key: "ITEM0001".into(),
                item_type: "journalArticle".into(),
                title: "Deep Learning in Hepatology".into(),
                creators_summary: "Smith et al.".into(),
                year: Some(2024),
                publication: Some("Nature".into()),
                date_added: "2024-05-01T10:00:00Z".into(),
                primary_attachment: None,
                attachment_count: 1,
                note_count: 0,
                fields: Some(f1),
                creators: Some(vec!["Jane Smith".into(), "Alan Jones".into()]),
                tags: Some(vec![
                    ItemTag { tag: "ML".into(), tag_type: 0 },
                    ItemTag { tag: "Hepatology".into(), tag_type: 0 },
                ]),
            },
            ItemSummary {
                key: "ITEM0002".into(),
                item_type: "book".into(),
                title: "Arctic Climate Systems".into(),
                creators_summary: "Lin".into(),
                year: Some(2019),
                publication: Some("Science Press".into()),
                date_added: "2020-02-01T10:00:00Z".into(),
                primary_attachment: None,
                attachment_count: 0,
                note_count: 2,
                fields: Some(f2),
                creators: Some(vec!["Mei Lin".into()]),
                tags: Some(vec![ItemTag { tag: "Climate".into(), tag_type: 0 }]),
            },
        ]
    }

    #[test]
    fn saved_search_match_all_and_match_any_multi_condition() {
        let items = sample_items();

        // Match ALL: title contains "deep" AND year > 2020 AND tag is "ml"
        let def_all = SavedSearchDef {
            key: "SS1".into(),
            name: "Recent Deep ML".into(),
            match_all: true,
            conditions: vec![
                SavedSearchCondition {
                    field: "title".into(),
                    operator: "contains".into(),
                    value: "deep".into(),
                },
                SavedSearchCondition {
                    field: "year".into(),
                    operator: "greaterThan".into(),
                    value: "2020".into(),
                },
                SavedSearchCondition {
                    field: "tag".into(),
                    operator: "is".into(),
                    value: "ml".into(),
                },
            ],
        };
        let hits = evaluate_saved_search(&def_all, &items);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "ITEM0001");

        // Match ANY: itemType is book OR DOI startsWith "10.1038"
        let def_any = SavedSearchDef {
            key: "SS2".into(),
            name: "Books or Nature".into(),
            match_all: false,
            conditions: vec![
                SavedSearchCondition {
                    field: "itemType".into(),
                    operator: "is".into(),
                    value: "book".into(),
                },
                SavedSearchCondition {
                    field: "DOI".into(),
                    operator: "startsWith".into(),
                    value: "10.1038".into(),
                },
            ],
        };
        let hits = evaluate_saved_search(&def_any, &items);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn saved_search_covers_all_fields_and_operators() {
        let items = sample_items();

        // creator contains, abstractNote contains, extra contains, year lessThan, doesNotContain, isNot
        assert!(item_matches_condition(
            &items[0],
            &SavedSearchCondition {
                field: "creator".into(),
                operator: "contains".into(),
                value: "smith".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[0],
            &SavedSearchCondition {
                field: "abstractNote".into(),
                operator: "contains".into(),
                value: "transplant".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[0],
            &SavedSearchCondition {
                field: "extra".into(),
                operator: "contains".into(),
                value: "smith2024deep".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[1],
            &SavedSearchCondition {
                field: "year".into(),
                operator: "lessThan".into(),
                value: "2020".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[1],
            &SavedSearchCondition {
                field: "publicationTitle".into(),
                operator: "doesNotContain".into(),
                value: "Nature".into(),
            }
        ));
        assert!(item_matches_condition(
            &items[1],
            &SavedSearchCondition {
                field: "itemType".into(),
                operator: "isNot".into(),
                value: "journalArticle".into(),
            }
        ));
    }

    #[test]
    fn persisted_prefs_deserializes_legacy_json_without_new_fields() {
        let legacy = json!({
            "theme_mode": "dark",
            "color_scheme": "paper",
            "custom_accent": "#2f6fdc",
            "font_choice": "inter",
            "base_font_size": 13.0,
            "view_mode": "cards",
            "group_by": "year",
            "sort_levels": [{ "key": "year", "dir": "desc" }],
            "qmode": "titleCreatorYear",
            "left_open": true,
            "right_open": true,
            "sidebar_width": 244.0,
            "itempane_width": 390.0,
            "cite_engine": "citeproc",
            "cite_style": "apa",
            "card_density": "comfortable",
            "show_unread_dots": true
        });
        let prefs: PersistedPrefs = serde_json::from_value(legacy).unwrap();
        assert!(!prefs.show_card_abstract);
        assert!(prefs.show_card_venue);
        assert!(!prefs.show_card_doi);
        assert!(!prefs.show_card_citekey);
        assert!(prefs.show_card_actions);
        assert!(prefs.show_card_tags);
        assert!(prefs.show_card_star);
        assert!(prefs.show_card_icons);
        assert_eq!(prefs.visible_columns, default_visible_columns());
        assert_eq!(prefs.column_widths.get("title"), Some(&360.0));
    }
}
