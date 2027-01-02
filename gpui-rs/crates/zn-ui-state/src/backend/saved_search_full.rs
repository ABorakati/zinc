//! Full saved / advanced searches.
//!
//! The editor catalogue lives in `zn-search::searches::catalogue`; this module converts the
//! UI's saved-search rows into that engine and runs every saved-search view through
//! `compile_search` (`ListOptions.extra_filter`), so collections, notes, full text, dates,
//! tags and the four options all affect the results, their sorting, paging and totals.
//!
//! The old app filtered only the first loaded page in memory (`evaluate_saved_search`), which
//! gave empty or wrong lists for conditions it did not know.

use gpui::Context;
use serde_json::{json, Value};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::SqlBackend;
use zn_db::db::collections::Collection;
use zn_db::db::items::{list_items, ExtraFilter, ItemSummary, ListOptions};
use zn_db::db::libraries::USER_LIBRARY;
use zn_search::searches::eval::{
    compile_saved_search_def, compile_search, compile_search_for_level, CompiledSearch,
};
use zn_search::searches::store::{create_saved_search, update_saved_search};
use zn_search::searches::types::{
    MatchMode, SavedSearchDef as EngineSavedSearchDef, SearchCondition, SearchDefinition,
    SearchOptions,
};

use super::{AppState, SystemClock};
use crate::types::{
    ActiveAdvancedSearch, ActiveTab, AdvancedSearchOptionFlag, LibraryView, SavedSearchCondition,
    SavedSearchDef, SavedSearchInfo, SavedSearchOptions, ToastKind,
};

// The editor catalogue, re-exported so the UI crate needs no direct `zn-search` dependency.
// Display-label helpers are wrapped below to translate via `zn-i18n` / `zn_base::schema_l10n`
// without making `zn-search` depend on `zn-i18n`.
pub use zn_search::searches::catalogue::{
    base_fields, field_kind, more_fields, operators_for, parse_period, period_value, FieldDef,
    FILE_TYPES, PERIOD_UNITS,
};
pub use zn_search::searches::eval::FieldKind;
pub use zn_search::searches::types::{ConditionGroup, ConditionNode, Operator, SearchResultLevel};

/// Localized display label for an Advanced Search field (base fields via `zn-i18n`,
/// schema fields via `zn_base::schema_l10n`). Byte-identical to `zn_search` in English.
pub fn field_label(field: &str) -> String {
    use zn_i18n::MsgId;
    let base_id = match field {
        f if f.eq_ignore_ascii_case("title") => Some(MsgId::ColTitle),
        f if f.eq_ignore_ascii_case("creator") => Some(MsgId::ColCreator),
        f if f.eq_ignore_ascii_case("year") => Some(MsgId::ColYear),
        f if f.eq_ignore_ascii_case("date") => Some(MsgId::ColDate),
        f if f.eq_ignore_ascii_case("dateAdded") => Some(MsgId::ColDateAdded),
        f if f.eq_ignore_ascii_case("dateModified") => Some(MsgId::ColDateModified),
        f if f.eq_ignore_ascii_case("publicationTitle") => Some(MsgId::ColPublication),
        f if f.eq_ignore_ascii_case("itemType") => Some(MsgId::ColItemType),
        f if f.eq_ignore_ascii_case("tag") => Some(MsgId::AdvSearchFieldTag),
        f if f.eq_ignore_ascii_case("collection") => Some(MsgId::ChromeColStyleDefaultName),
        f if f.eq_ignore_ascii_case("note") => Some(MsgId::ListChildNote),
        f if f.eq_ignore_ascii_case("attachmentFileType") => Some(MsgId::AdvSearchFieldAttachFileType),
        f if f.eq_ignore_ascii_case("fulltextContent") => Some(MsgId::AdvSearchFieldAttachContent),
        f if f.eq_ignore_ascii_case("anyField") => Some(MsgId::AdvSearchFieldAllFieldsTags),
        f if f.eq_ignore_ascii_case("annotationType") => Some(MsgId::AdvSearchFieldAnnotType),
        f if f.eq_ignore_ascii_case("annotationColor") => Some(MsgId::AdvSearchFieldAnnotColor),
        f if f.eq_ignore_ascii_case("annotationAuthor") => Some(MsgId::AdvSearchFieldAnnotAuthor),
        f if f.eq_ignore_ascii_case("attachmentStorageType") => Some(MsgId::AdvSearchFieldAttachStorageType),
        f if f.eq_ignore_ascii_case("attachmentLastRead") => Some(MsgId::AdvSearchFieldAttachLastRead),
        f if f.eq_ignore_ascii_case("annotationCount") => Some(MsgId::AdvSearchFieldAnnotCount),
        f if f.eq_ignore_ascii_case("attachmentCount") => Some(MsgId::AdvSearchFieldAttachCount),
        f if f.eq_ignore_ascii_case("noteCount") => Some(MsgId::AdvSearchFieldNoteCount),
        f if f.eq_ignore_ascii_case("tagCount") => Some(MsgId::AdvSearchFieldTagCount),
        _ => None,
    };
    if let Some(id) = base_id {
        return zn_i18n::t(id).to_string();
    }
    let en = zn_search::searches::catalogue::field_label(field);
    let loc = zn_i18n::active_locale();
    if loc == zn_i18n::ENGLISH_LOCALE {
        return en;
    }
    if loc.as_str().starts_with("qps-") {
        return zn_i18n::pseudolocalize(&en, zn_i18n::is_rtl());
    }
    let localized = zn_base::schema_l10n::field_label(loc.as_str(), field);
    if localized != field {
        localized.to_owned()
    } else {
        en
    }
}

/// Localized display label for an Advanced Search operator.
pub fn operator_label(op: &str) -> zn_i18n::SharedText {
    use zn_i18n::MsgId;
    zn_i18n::t(match op {
        "is" => MsgId::AdvSearchOpIs,
        "isNot" => MsgId::AdvSearchOpIsNot,
        "contains" => MsgId::AdvSearchOpContains,
        "doesNotContain" => MsgId::AdvSearchOpDoesNotContain,
        "beginsWith" | "startsWith" => MsgId::AdvSearchOpBeginsWith,
        "isBefore" | "lessThan" => MsgId::AdvSearchOpIsBefore,
        "isAfter" | "greaterThan" => MsgId::AdvSearchOpIsAfter,
        "isInTheLast" => MsgId::AdvSearchOpIsInTheLast,
        "isEmpty" => MsgId::AdvSearchOpIsEmpty,
        "isNotEmpty" => MsgId::AdvSearchOpIsNotEmpty,
        "isGreaterThan" => MsgId::AdvSearchOpIsGreaterThan,
        "isLessThan" => MsgId::AdvSearchOpIsLessThan,
        _ => MsgId::AdvSearchOpContains,
    })
}

/// Localized value placeholder for an Advanced Search condition input.
pub fn value_placeholder(kind: FieldKind, operator: Operator) -> zn_i18n::SharedText {
    use zn_i18n::{MsgId, SharedText};
    if operator.is_valueless() {
        return SharedText::Static("");
    }
    if operator == Operator::IsInTheLast {
        return zn_i18n::t(MsgId::AdvSearchPhInTheLast);
    }
    match kind {
        FieldKind::ItemType => zn_i18n::t(MsgId::AdvSearchPhItemType),
        FieldKind::Collection => zn_i18n::t(MsgId::AdvSearchPhCollection),
        FieldKind::FileType => zn_i18n::t(MsgId::AdvSearchPhFileType),
        FieldKind::AnnotationType => zn_i18n::t(MsgId::AdvSearchPhAnnotType),
        FieldKind::AnnotationColor => SharedText::Static("#ffd400"),
        FieldKind::AnnotationAuthor => zn_i18n::t(MsgId::AdvSearchPhAnnotAuthor),
        FieldKind::AttachmentStorageType => zn_i18n::t(MsgId::AdvSearchPhStorageType),
        FieldKind::Date | FieldKind::Datetime | FieldKind::AttachmentLastRead => {
            SharedText::Static("YYYY-MM-DD")
        }
        FieldKind::Year => SharedText::Static("2020"),
        FieldKind::Count => SharedText::Static("0"),
        FieldKind::Note | FieldKind::Fulltext => zn_i18n::t(MsgId::AdvSearchPhFulltext),
        FieldKind::Tag => zn_i18n::t(MsgId::AdvSearchPhTag),
        _ => zn_i18n::t(MsgId::AdvSearchMatchValuePh),
    }
}

/// Localized `(id, label)` list of item types for the Advanced Search picker.
pub fn item_types() -> Vec<(String, String)> {
    zn_search::searches::catalogue::item_types()
        .into_iter()
        .map(|(id, _)| {
            let label = zn_ui_theme::localized_item_type_label(&id).to_string();
            (id, label)
        })
        .collect()
}

/// Localized `(id, label)` list of attachment file types for the Advanced Search picker.
pub fn file_types() -> Vec<(&'static str, zn_i18n::SharedText)> {
    use zn_i18n::{MsgId, SharedText};
    zn_search::searches::catalogue::file_types()
        .iter()
        .map(|&(id, fallback)| {
            let label = match id {
                "image" => zn_i18n::t(MsgId::AdvSearchAnnotImage),
                "snapshot" => zn_i18n::t(MsgId::AdvSearchFileSnapshot),
                "audio" => zn_i18n::t(MsgId::AdvSearchFileAudio),
                "video" => zn_i18n::t(MsgId::AdvSearchFileVideo),
                "document" => zn_i18n::t(MsgId::AdvSearchFileDocument),
                _ => SharedText::Static(fallback),
            };
            (id, label)
        })
        .collect()
}

/// Localized chip label for an `isInTheLast` period unit (`days`, `weeks`, `months`, `years`).
pub fn period_unit_chip_label(unit: &str) -> zn_i18n::SharedText {
    use zn_i18n::MsgId;
    zn_i18n::t(match unit {
        "days" => MsgId::AdvSearchUnitDaysChip,
        "weeks" => MsgId::AdvSearchUnitWeeksChip,
        "years" => MsgId::AdvSearchUnitYearsChip,
        _ => MsgId::AdvSearchUnitMonthsChip,
    })
}

/// What the Advanced Search window shows while its conditions change.
#[derive(Debug, Clone, Default)]
pub struct SavedSearchPreview {
    /// Every item the compiled search matches (not just the listed ones).
    pub total: i64,
    pub items: Vec<ItemSummary>,
    /// A sentence saying why the search cannot run, if it cannot.
    pub error: Option<String>,
}

#[cfg(not(target_arch = "wasm32"))]
fn now_ms() -> i64 {
    zn_search::searches::eval::system_now_ms()
}

#[cfg(target_arch = "wasm32")]
fn now_ms() -> i64 {
    0
}

/// The engine operator behind an editor operator name (the first editor used the names
/// `startsWith`, `greaterThan` and `lessThan`).
pub fn canonical_operator(op: &str) -> Option<Operator> {
    match op {
        "startsWith" => Some(Operator::BeginsWith),
        "greaterThan" => Some(Operator::IsAfter),
        "lessThan" => Some(Operator::IsBefore),
        other => Operator::parse(other),
    }
}

/// The editor name of an engine operator (what a saved row carries in memory).
pub fn editor_operator(op: Operator) -> &'static str {
    match op {
        Operator::BeginsWith => "startsWith",
        Operator::IsAfter => "greaterThan",
        Operator::IsBefore => "lessThan",
        other => other.as_str(),
    }
}

/// Whether the row is filled in. "is empty" and "is not empty" need no value.
fn is_complete(row: &SavedSearchCondition) -> bool {
    !row.value.trim().is_empty() || canonical_operator(&row.operator).is_some_and(Operator::is_valueless)
}

/// Convert editor rows into engine conditions, dropping the rows that are not filled in.
pub fn to_conditions(rows: &[SavedSearchCondition]) -> CoreResult<Vec<SearchCondition>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows.iter().filter(|row| is_complete(row)) {
        let value = row.value.trim();
        let operator = canonical_operator(&row.operator).ok_or_else(|| {
            CoreError::http(400, format!("unknown search operator: {}", row.operator))
        })?;
        out.push(SearchCondition {
            field: row.field.clone(),
            operator,
            value: value.to_owned(),
        });
    }
    Ok(out)
}

/// The engine options of a saved search.
pub fn to_options(match_all: bool, options: SavedSearchOptions) -> SearchOptions {
    SearchOptions {
        match_mode: if match_all {
            MatchMode::All
        } else {
            MatchMode::Any
        },
        include_parents_and_children: options.include_parents_and_children,
        search_subcollections: options.search_subcollections,
        top_level_only: options.top_level_only,
        include_trash: options.include_trash,
    }
}

/// The four options read back from the database.
pub fn options_from_engine(options: SearchOptions) -> SavedSearchOptions {
    SavedSearchOptions {
        include_parents_and_children: options.include_parents_and_children,
        search_subcollections: options.search_subcollections,
        top_level_only: options.top_level_only,
        include_trash: options.include_trash,
    }
}

/// The engine definition of a saved search.
pub fn to_definition(def: &SavedSearchDef) -> CoreResult<SearchDefinition> {
    Ok(SearchDefinition {
        conditions: to_conditions(&def.conditions)?,
        options: to_options(def.match_all, def.options),
    })
}

/// Compile a saved search into SQL over item alias `i`.
pub fn compile_def(db: &dyn SqlBackend, def: &SavedSearchDef) -> CoreResult<CompiledSearch> {
    let definition = to_definition(def)?;
    compile_search(db, &definition, now_ms())
}

/// The list filter of a saved search. A search that cannot compile matches nothing, so a
/// damaged database row shows an empty view instead of the whole library.
pub fn extra_filter(db: &dyn SqlBackend, def: &SavedSearchDef) -> ExtraFilter {
    match compile_def(db, def) {
        Ok(compiled) => ExtraFilter {
            sql: compiled.sql,
            params: compiled.params,
            include_trash: compiled.include_trash,
        },
        Err(_) => ExtraFilter {
            sql: "0".to_owned(),
            params: Vec::new(),
            include_trash: def.options.include_trash,
        },
    }
}

/// The engine definition of the rows being edited, without saving them.
pub fn draft_definition(
    match_all: bool,
    conditions: &[SavedSearchCondition],
    options: SavedSearchOptions,
) -> CoreResult<SearchDefinition> {
    Ok(SearchDefinition {
        conditions: to_conditions(conditions)?,
        options: to_options(match_all, options),
    })
}

/// Run one page of the rows being edited, for the live result list of the dialog.
pub fn preview(
    db: &dyn SqlBackend,
    library_id: i64,
    match_all: bool,
    conditions: &[SavedSearchCondition],
    options: SavedSearchOptions,
    limit: i64,
) -> SavedSearchPreview {
    let definition = match draft_definition(match_all, conditions, options) {
        Ok(definition) => definition,
        Err(err) => {
            return SavedSearchPreview {
                error: Some(err.to_string()),
                ..Default::default()
            };
        }
    };
    let compiled = match compile_search(db, &definition, now_ms()) {
        Ok(compiled) => compiled,
        Err(err) => {
            return SavedSearchPreview {
                error: Some(err.to_string()),
                ..Default::default()
            };
        }
    };
    if compiled.empty {
        return SavedSearchPreview::default();
    }
    let list_options = ListOptions {
        library: Some(library_id),
        limit: Some(limit.clamp(1, 1000)),
        offset: Some(0),
        fields: vec![
            "DOI".into(),
            "citationKey".into(),
            "abstractNote".into(),
            "extra".into(),
        ],
        include: vec!["creators".into(), "tags".into()],
        extra_filter: Some(ExtraFilter {
            sql: compiled.sql,
            params: compiled.params,
            include_trash: compiled.include_trash,
        }),
        ..Default::default()
    };
    match list_items(db, &list_options) {
        Ok(list) => SavedSearchPreview {
            total: list.total,
            items: list.items,
            error: None,
        },
        Err(err) => SavedSearchPreview {
            error: Some(err.to_string()),
            ..Default::default()
        },
    }
}

impl AppState {
    /// Live results of the rows being edited: the compiled search's total and its first page.
    pub fn preview_saved_search(
        &self,
        match_all: bool,
        conditions: &[SavedSearchCondition],
        options: SavedSearchOptions,
        limit: i64,
    ) -> SavedSearchPreview {
        preview(&*self.db, self.library_id, match_all, conditions, options, limit)
    }

    /// The number of items a set of rows matches, for the old counter entry point.
    pub fn preview_saved_search_count_full(
        &self,
        match_all: bool,
        conditions: &[SavedSearchCondition],
    ) -> usize {
        preview(&*self.db, self.library_id, match_all, conditions, SavedSearchOptions::default(), 1)
            .total as usize
    }

    /// A free `MEM…` key for a saved search that is not in SQLite.
    fn next_memory_search_key(&self) -> String {
        let mut n = self.saved_search_defs.len() + 1;
        loop {
            let key = format!("MEM{n:05}");
            if !self.saved_search_defs.iter().any(|s| s.key == key) {
                return key;
            }
            n += 1;
        }
    }

    /// Save (create or edit) a saved search with all its options. The definition is compiled
    /// first, so a search that cannot run is never stored.
    pub fn save_saved_search_with_options(
        &mut self,
        edit_key: Option<&str>,
        name: &str,
        match_all: bool,
        conditions: Vec<SavedSearchCondition>,
        options: SavedSearchOptions,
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
            .filter(is_complete)
            .map(|mut c| {
                c.value = c.value.trim().to_owned();
                c
            })
            .collect();
        if active.is_empty() {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastAddSearchCondition).to_string(), None, ToastKind::Error, cx);
            return;
        }

        let candidate = SavedSearchDef {
            key: String::new(),
            name: final_name.to_owned(),
            match_all,
            conditions: active.clone(),
            options,
        };
        if let Err(err) = compile_def(&*self.db, &candidate) {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastSearchCannotRun).to_string(),
                Some(err.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        if !self.guard_library_writable(USER_LIBRARY, cx) {
            return;
        }

        let db_conds: Vec<Value> = active
            .iter()
            .map(|c| {
                json!({
                    "field": c.field,
                    "operator": canonical_operator(&c.operator)
                        .map(|op| op.as_str())
                        .unwrap_or("contains"),
                    "value": c.value,
                })
            })
            .collect();
        let db_opts = json!({
            "match": if match_all { "all" } else { "any" },
            "includeParentsAndChildren": options.include_parents_and_children,
            "searchSubcollections": options.search_subcollections,
            "topLevelOnly": options.top_level_only,
            "includeTrash": options.include_trash,
        });
        let clock = SystemClock;
        let before = edit_key.and_then(|key| self.saved_search_value(key));

        let saved_key = if let Some(ek) = edit_key {
            if !ek.starts_with("MEM") {
                match update_saved_search(
                    &*self.db,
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
                            d.options = options;
                        }
                        ek.to_owned()
                    }
                }
            } else {
                if let Some(d) = self.saved_search_defs.iter_mut().find(|s| s.key == ek) {
                    d.name = final_name.to_owned();
                    d.match_all = match_all;
                    d.conditions = active.clone();
                    d.options = options;
                }
                ek.to_owned()
            }
        } else {
            match create_saved_search(
                &*self.db,
                &json!({
                    "name": final_name,
                    "conditions": db_conds,
                    "options": db_opts,
                }),
                &clock,
            ) {
                Ok(s) => s.key,
                Err(_) => {
                    let key = self.next_memory_search_key();
                    self.saved_search_defs.push(SavedSearchDef {
                        key: key.clone(),
                        name: final_name.to_owned(),
                        match_all,
                        conditions: active.clone(),
                        options,
                    });
                    key
                }
            }
        };

        self.services.acknowledge_db_self_write();
        self.record_saved_search_undo(
            if edit_key.is_some() { zn_i18n::MsgId::DialogA11yEditSavedSearch } else { zn_i18n::MsgId::SidebarNewSavedSearchTip },
            &saved_key,
            before,
        );
        self.active_advanced_search = None;
        self.active_advanced_search_tree = None;
        self.active_advanced_search_level = SearchResultLevel::TopLevelItems;
        self.apply_saved_search_update_sync_full(&saved_key, final_name, match_all, active, options);
        self.searches_section_open = true;
        self.set_view(LibraryView::SavedSearch(saved_key), cx);
    }

    /// Reconciles an edited/created saved search in memory and immediately refreshes the list
    /// when that saved search is the active view.
    pub fn apply_saved_search_update_sync_full(
        &mut self,
        saved_key: &str,
        final_name: &str,
        match_all: bool,
        active: Vec<SavedSearchCondition>,
        options: SavedSearchOptions,
    ) {
        self.reload_all_sync();
        if let Some(d) = self
            .saved_search_defs
            .iter_mut()
            .find(|s| s.key == saved_key)
        {
            d.conditions = active;
            d.match_all = match_all;
            d.name = final_name.to_owned();
            d.options = options;
        } else {
            self.saved_search_defs.push(SavedSearchDef {
                key: saved_key.to_owned(),
                name: final_name.to_owned(),
                match_all,
                conditions: active,
                options,
            });
        }
        if let Some(info) = self.saved_searches.iter_mut().find(|s| s.key == saved_key) {
            info.name = final_name.to_owned();
        } else {
            self.saved_searches.push(SavedSearchInfo {
                key: saved_key.to_owned(),
                name: final_name.to_owned(),
            });
        }
        if self.view == LibraryView::SavedSearch(saved_key.to_owned()) {
            self.reload_items_sync();
            self.load_selected_detail_sync();
        }
    }

    /// Run the rows being edited without saving them: sets an active ad-hoc advanced search
    /// filter on the current library view without adding a Saved Search to the sidebar.
    pub fn run_saved_search_now(
        &mut self,
        match_all: bool,
        conditions: Vec<SavedSearchCondition>,
        options: SavedSearchOptions,
        cx: &mut Context<Self>,
    ) {
        let active: Vec<SavedSearchCondition> = conditions
            .into_iter()
            .filter(is_complete)
            .map(|mut c| {
                c.value = c.value.trim().to_owned();
                c
            })
            .collect();
        if active.is_empty() {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastAddSearchCondition).to_string(), None, ToastKind::Error, cx);
            return;
        }
        let candidate = SavedSearchDef {
            key: String::new(),
            name: "Advanced Search".to_owned(),
            match_all,
            conditions: active.clone(),
            options,
        };
        if let Err(err) = compile_def(&*self.db, &candidate) {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastSearchCannotRun).to_string(),
                Some(err.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        self.active_advanced_search_tree = None;
        self.active_advanced_search_level = SearchResultLevel::TopLevelItems;
        self.active_advanced_search = Some(ActiveAdvancedSearch {
            match_all,
            conditions: active,
            options,
        });
        if !matches!(self.active_tab, ActiveTab::NewTab(_)) {
            self.select_tab(ActiveTab::Library, cx);
        }
        if self.view == LibraryView::Duplicates {
            self.view = LibraryView::MyLibrary;
        }
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// Run a nested boolean condition-tree advanced search (optionally targeting attachments,
    /// annotations, or notes) without saving it to the sidebar.
    pub fn run_advanced_search_tree(
        &mut self,
        tree: ConditionGroup,
        result_level: SearchResultLevel,
        options: Vec<AdvancedSearchOptionFlag>,
        cx: &mut Context<Self>,
    ) {
        if tree.count_leaves() == 0 {
            self.toast(zn_i18n::t(zn_i18n::MsgId::ToastAddSearchCondition).to_string(), None, ToastKind::Error, cx);
            return;
        }
        let saved_opts = SavedSearchOptions {
            include_parents_and_children: options
                .contains(&AdvancedSearchOptionFlag::IncludeParentsAndChildren),
            search_subcollections: options
                .contains(&AdvancedSearchOptionFlag::SearchSubcollections),
            top_level_only: options.contains(&AdvancedSearchOptionFlag::TopLevelOnly),
            include_trash: options.contains(&AdvancedSearchOptionFlag::IncludeTrash),
        };
        if let Err(err) = compile_tree_extra_filter(&*self.db, &tree, result_level, saved_opts) {
            self.toast(
                zn_i18n::t(zn_i18n::MsgId::ToastSearchCannotRun).to_string(),
                Some(err.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        self.active_advanced_search_tree = Some(tree.clone());
        self.active_advanced_search_level = result_level;
        self.active_advanced_search = Some(ActiveAdvancedSearch {
            match_all: tree.match_all,
            conditions: Vec::new(),
            options: saved_opts,
        });
        if !matches!(self.active_tab, ActiveTab::NewTab(_)) {
            self.select_tab(ActiveTab::Library, cx);
        }
        if self.view == LibraryView::Duplicates {
            self.view = LibraryView::MyLibrary;
        }
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// Clear the active ad-hoc advanced search filter and reload the list.
    pub fn clear_advanced_search(&mut self, cx: &mut Context<Self>) {
        let had_flat = self.active_advanced_search.take().is_some();
        let had_tree = self.active_advanced_search_tree.take().is_some();
        self.active_advanced_search_level = SearchResultLevel::TopLevelItems;
        if had_flat || had_tree {
            self.reload_items_async_or_sync(cx);
            cx.notify();
        }
    }

    /// Remove a single condition from the active ad-hoc advanced search; clears the filter when
    /// the last condition is removed.
    pub fn remove_advanced_search_condition(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(ref mut adv) = self.active_advanced_search else {
            return;
        };
        if index >= adv.conditions.len() {
            return;
        }
        adv.conditions.remove(index);
        if adv.conditions.is_empty() {
            self.active_advanced_search = None;
        }
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// Toggle between matching all conditions and matching any condition on the active ad-hoc
    /// advanced search.
    pub fn toggle_advanced_search_match_all(&mut self, cx: &mut Context<Self>) {
        let Some(ref mut adv) = self.active_advanced_search else {
            return;
        };
        if adv.conditions.len() < 2 {
            return;
        }
        adv.match_all = !adv.match_all;
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// Turn off a single option flag on the active ad-hoc advanced search.
    pub fn disable_advanced_search_option(
        &mut self,
        flag: AdvancedSearchOptionFlag,
        cx: &mut Context<Self>,
    ) {
        let Some(ref mut adv) = self.active_advanced_search else {
            return;
        };
        let slot = match flag {
            AdvancedSearchOptionFlag::IncludeParentsAndChildren => {
                &mut adv.options.include_parents_and_children
            }
            AdvancedSearchOptionFlag::SearchSubcollections => {
                &mut adv.options.search_subcollections
            }
            AdvancedSearchOptionFlag::TopLevelOnly => &mut adv.options.top_level_only,
            AdvancedSearchOptionFlag::IncludeTrash => &mut adv.options.include_trash,
        };
        if *slot {
            *slot = false;
            self.reload_items_async_or_sync(cx);
            cx.notify();
        }
    }

    /// Clear active quick search and ad-hoc advanced search filters while keeping tag filters.
    pub fn clear_search_filters(&mut self, cx: &mut Context<Self>) {
        let had_query = !self.filter_query.is_empty();
        let had_adv = self.active_advanced_search.take().is_some();
        let had_tree = self.active_advanced_search_tree.take().is_some();
        self.active_advanced_search_level = SearchResultLevel::TopLevelItems;
        if !had_query && !had_adv && !had_tree {
            return;
        }
        if had_query {
            self.filter_query.clear();
            self.fulltext_hits.clear();
            self.fulltext_total = 0;
            self.search_pending = false;
            self.list_load.begin_list_load();
        }
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }

    /// Clear every active overlay filter (quick search, tags, and ad-hoc advanced search).
    pub fn clear_all_active_filters(&mut self, cx: &mut Context<Self>) {
        let changed = !self.filter_query.is_empty()
            || !self.tag_filter.is_empty()
            || self.active_advanced_search.is_some()
            || self.active_advanced_search_tree.is_some();
        if !changed {
            return;
        }
        self.filter_query.clear();
        self.fulltext_hits.clear();
        self.fulltext_total = 0;
        self.tag_filter.clear();
        self.active_advanced_search = None;
        self.active_advanced_search_tree = None;
        self.active_advanced_search_level = SearchResultLevel::TopLevelItems;
        self.search_pending = false;
        self.list_load.begin_list_load();
        self.reload_items_async_or_sync(cx);
        cx.notify();
    }
}

/// Format one advanced / saved search condition into a plain-language summary for filter chips.
pub fn format_condition_summary(
    cond: &SavedSearchCondition,
    collections: &[Collection],
) -> String {
    let field_lbl = field_label(&cond.field);
    let op_lbl = operator_label(&cond.operator);
    let kind = field_kind(&cond.field);
    let canonical = canonical_operator(&cond.operator);
    let trimmed = cond.value.trim();

    if canonical.is_some_and(Operator::is_valueless) {
        return format!("{field_lbl} {op_lbl}");
    }
    if canonical == Some(Operator::IsInTheLast) {
        let (n, unit) = parse_period(trimmed);
        if !n.is_empty() {
            let count = n.parse::<i64>().unwrap_or(2);
            let period_id = match unit {
                "days" => zn_i18n::MsgId::AdvSearchPeriodDays,
                "weeks" => zn_i18n::MsgId::AdvSearchPeriodWeeks,
                "years" => zn_i18n::MsgId::AdvSearchPeriodYears,
                _ => zn_i18n::MsgId::AdvSearchPeriodMonths,
            };
            let period = zn_i18n::tp(period_id, count, &[("count", zn_i18n::Arg::Ltr(&n))]);
            return format!("{field_lbl} {op_lbl} {period}");
        }
    }

    match kind {
        FieldKind::Collection => {
            let name = collections
                .iter()
                .find(|c| c.key == trimmed)
                .map(|c| c.name.as_str())
                .unwrap_or(trimmed);
            format!("{field_lbl} {op_lbl} {name}")
        }
        FieldKind::ItemType => {
            let types = item_types();
            let lbl = types
                .iter()
                .find(|(id, _)| id == trimmed)
                .map(|(_, l)| l.as_str())
                .unwrap_or(trimmed);
            format!("{field_lbl} {op_lbl} {lbl}")
        }
        FieldKind::FileType => {
            let types = file_types();
            let lbl = types
                .iter()
                .find(|(id, _)| *id == trimmed)
                .map(|(_, l)| l.as_str())
                .unwrap_or(trimmed);
            format!("{field_lbl} {op_lbl} {lbl}")
        }
        FieldKind::Date | FieldKind::Datetime | FieldKind::Year => {
            format!("{field_lbl} {op_lbl} {trimmed}")
        }
        _ => format!("{field_lbl} {op_lbl} \"{trimmed}\""),
    }
}

/// Non-default boolean options enabled on a search, for display as filter chips.
pub fn format_option_chips(
    options: SavedSearchOptions,
) -> Vec<(AdvancedSearchOptionFlag, String)> {
    let mut out = Vec::new();
    if options.include_parents_and_children {
        out.push((
            AdvancedSearchOptionFlag::IncludeParentsAndChildren,
            zn_i18n::t(zn_i18n::MsgId::StateSavedSearchParentsChildren).to_string(),
        ));
    }
    if options.search_subcollections {
        out.push((
            AdvancedSearchOptionFlag::SearchSubcollections,
            zn_i18n::t(zn_i18n::MsgId::StateSavedSearchSubcollections).to_string(),
        ));
    }
    if options.top_level_only {
        out.push((
            AdvancedSearchOptionFlag::TopLevelOnly,
            zn_i18n::t(zn_i18n::MsgId::StateSavedSearchTopLevelOnly).to_string(),
        ));
    }
    if options.include_trash {
        out.push((
            AdvancedSearchOptionFlag::IncludeTrash,
            zn_i18n::t(zn_i18n::MsgId::StateSavedSearchIncludeTrash).to_string(),
        ));
    }
    out
}

/// Put a saved search's compiled predicate on a list request, so paging, sorting and totals
/// all come from SQL instead of a client-side filter.
pub fn apply_view_filter(
    db: &dyn SqlBackend,
    def: Option<&SavedSearchDef>,
    opts: &mut ListOptions,
) {
    opts.extra_filter = Some(match def {
        Some(def) => extra_filter(db, def),
        None => ExtraFilter {
            sql: "0".to_owned(),
            params: Vec::new(),
            include_trash: false,
        },
    });
}

/// Compile a nested condition tree and result level into an [`ExtraFilter`] over `items i`.
pub fn compile_tree_extra_filter(
    db: &dyn SqlBackend,
    tree: &ConditionGroup,
    result_level: SearchResultLevel,
    options: SavedSearchOptions,
) -> CoreResult<ExtraFilter> {
    let def = EngineSavedSearchDef {
        conditions: Vec::new(),
        condition_tree: Some(tree.clone()),
        options: to_options(tree.match_all, options),
        result_level,
    };
    if result_level == SearchResultLevel::TopLevelItems {
        let compiled = compile_saved_search_def(db, &def, now_ms())?;
        return Ok(ExtraFilter {
            sql: compiled.sql,
            params: compiled.params,
            include_trash: compiled.include_trash,
        });
    }
    let compiled = compile_search_for_level(db, &def, now_ms())?;
    if compiled.empty {
        return Ok(ExtraFilter {
            sql: "0".to_owned(),
            params: Vec::new(),
            include_trash: compiled.include_trash,
        });
    }
    let sql = match result_level {
        SearchResultLevel::TopLevelItems => compiled.where_sql,
        SearchResultLevel::Attachments => format!(
            "i.key IN (SELECT COALESCE(a_lvl.parent_key, a_lvl.key) FROM items a_lvl WHERE a_lvl.key IN (SELECT {key} FROM {from} WHERE {wh}))",
            key = compiled.key_expr,
            from = compiled.from_sql,
            wh = compiled.where_sql,
        ),
        SearchResultLevel::Notes => format!(
            "i.key IN (SELECT COALESCE(n_lvl.parent_key, n_lvl.key) FROM items n_lvl WHERE n_lvl.key IN (SELECT {key} FROM {from} WHERE {wh}))",
            key = compiled.key_expr,
            from = compiled.from_sql,
            wh = compiled.where_sql,
        ),
        SearchResultLevel::Annotations => format!(
            "i.key IN (SELECT COALESCE(att_lvl.parent_key, att_lvl.key) FROM annotations an_lvl JOIN items att_lvl ON att_lvl.key = an_lvl.attachment_key WHERE an_lvl.key IN (SELECT {key} FROM {from} WHERE {wh}))",
            key = compiled.key_expr,
            from = compiled.from_sql,
            wh = compiled.where_sql,
        ),
    };
    Ok(ExtraFilter {
        sql,
        params: compiled.params,
        include_trash: compiled.include_trash,
    })
}

/// Apply an active nested advanced-search tree predicate onto `opts.extra_filter`, AND-combining
/// with any existing view predicate.
pub fn apply_active_advanced_tree_filter(
    db: &dyn SqlBackend,
    tree: &ConditionGroup,
    result_level: SearchResultLevel,
    options: SavedSearchOptions,
    opts: &mut ListOptions,
) {
    let next = compile_tree_extra_filter(db, tree, result_level, options).unwrap_or_else(|_| {
        ExtraFilter {
            sql: "0".to_owned(),
            params: Vec::new(),
            include_trash: options.include_trash,
        }
    });
    and_extra_filter(opts, next);
}

/// AND-combine `next` onto `opts.extra_filter`.
pub(super) fn and_extra_filter(opts: &mut ListOptions, next: ExtraFilter) {
    opts.extra_filter = Some(match opts.extra_filter.take() {
        None => next,
        Some(mut prev) => {
            prev.sql = format!("({}) AND ({})", prev.sql, next.sql);
            prev.params.extend(next.params);
            prev.include_trash = prev.include_trash || next.include_trash;
            prev
        }
    });
}

/// Apply an active ad-hoc advanced search predicate onto `opts.extra_filter`, AND-combining with
/// any existing view predicate (e.g. a saved search view).
pub fn apply_active_advanced_filter(
    db: &dyn SqlBackend,
    adv: &ActiveAdvancedSearch,
    opts: &mut ListOptions,
) {
    let def = SavedSearchDef {
        key: String::new(),
        name: "Advanced Search".to_owned(),
        match_all: adv.match_all,
        conditions: adv.conditions.clone(),
        options: adv.options,
    };
    let next = extra_filter(db, &def);
    and_extra_filter(opts, next);
}
