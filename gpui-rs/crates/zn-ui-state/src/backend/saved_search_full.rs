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
use zn_db::db::items::{list_items, ExtraFilter, ItemSummary, ListOptions};
use zn_search::searches::eval::{compile_search, CompiledSearch};
use zn_search::searches::store::{create_saved_search, update_saved_search};
use zn_search::searches::types::{MatchMode, SearchCondition, SearchDefinition, SearchOptions};

use super::{AppState, SystemClock};
use crate::types::{
    LibraryView, SavedSearchCondition, SavedSearchDef, SavedSearchInfo, SavedSearchOptions,
    ToastKind,
};

// The editor catalogue, re-exported so the UI crate needs no direct `zn-search` dependency.
pub use zn_search::searches::catalogue::{
    base_fields, field_kind, field_label, file_types, item_types, more_fields, operator_label,
    operators_for, parse_period, period_value, value_placeholder, FieldDef, FILE_TYPES,
    PERIOD_UNITS,
};
pub use zn_search::searches::eval::FieldKind;
pub use zn_search::searches::types::Operator;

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

/// Convert editor rows into engine conditions, dropping blank values.
pub fn to_conditions(rows: &[SavedSearchCondition]) -> CoreResult<Vec<SearchCondition>> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let value = row.value.trim();
        if value.is_empty() {
            continue;
        }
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
            .filter(|c| !c.value.trim().is_empty())
            .map(|mut c| {
                c.value = c.value.trim().to_owned();
                c
            })
            .collect();
        if active.is_empty() {
            self.toast("Add at least one search condition", None, ToastKind::Error, cx);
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
                "This search cannot run",
                Some(err.to_string()),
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
        self.apply_saved_search_update_sync_full(&saved_key, final_name, match_all, active, options);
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

    /// Run the rows being edited without saving them: an in-memory saved search becomes the
    /// active view, so the list shows exactly what a saved search would show.
    pub fn run_saved_search_now(
        &mut self,
        match_all: bool,
        conditions: Vec<SavedSearchCondition>,
        options: SavedSearchOptions,
        cx: &mut Context<Self>,
    ) {
        let active: Vec<SavedSearchCondition> = conditions
            .into_iter()
            .filter(|c| !c.value.trim().is_empty())
            .map(|mut c| {
                c.value = c.value.trim().to_owned();
                c
            })
            .collect();
        if active.is_empty() {
            self.toast("Add at least one search condition", None, ToastKind::Error, cx);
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
                "This search cannot run",
                Some(err.to_string()),
                ToastKind::Error,
                cx,
            );
            return;
        }
        let key = self.next_memory_search_key();
        self.saved_search_defs.push(SavedSearchDef {
            key: key.clone(),
            name: "Advanced Search".to_owned(),
            match_all,
            conditions: active,
            options,
        });
        self.saved_searches.push(SavedSearchInfo {
            key: key.clone(),
            name: "Advanced Search".to_owned(),
        });
        self.set_view(LibraryView::SavedSearch(key), cx);
    }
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
