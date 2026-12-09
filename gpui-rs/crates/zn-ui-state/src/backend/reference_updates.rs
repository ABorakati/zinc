//! Off-UI-thread "Find Reference Updates" & Preprint → Published upgrade session
//! state and database apply logic.

use std::collections::HashSet;
use std::sync::Arc;

use gpui::{AsyncApp, Context, WeakEntity};
use serde_json::{Map, Value};
use zn_connector::additems::reference_updates::{
    ChangeKind, FieldDiff, PreprintUpgradeInfo, ReferenceUpdateOptions, ReferenceUpdateProposal,
    UpdateCheckStatus, build_update_patch, find_reference_updates,
};
use zn_connector::references::sources::NetOptions;
use zn_db::db::items::{get_item_detail, patch_item};

use crate::types::{ActiveDialog, ToastKind};

use super::{AppState, MetadataHttpHook};

/// One item's update check result and user field selection inside a review session.
#[derive(Debug, Clone)]
pub struct ReferenceUpdateEntry {
    pub item_key: String,
    pub current_data: Map<String, Value>,
    pub proposal: ReferenceUpdateProposal,
    pub selected_fields: HashSet<String>,
    pub applied: bool,
    pub skipped: bool,
    pub error: Option<String>,
}

impl ReferenceUpdateEntry {
    pub fn has_changes(&self) -> bool {
        !self.proposal.diffs.is_empty()
    }

    pub fn is_pending_review(&self) -> bool {
        !self.applied && !self.skipped && self.has_changes()
    }

    pub fn selected_count(&self) -> usize {
        self.proposal
            .diffs
            .iter()
            .filter(|d| self.selected_fields.contains(&d.field))
            .count()
    }

    pub fn is_field_selected(&self, field: &str) -> bool {
        self.selected_fields.contains(field)
    }

    pub fn preprint_upgrade(&self) -> Option<&PreprintUpgradeInfo> {
        self.proposal.preprint_upgrade.as_ref()
    }

    pub fn diffs(&self) -> &[FieldDiff] {
        &self.proposal.diffs
    }
}

/// Active single-item or multi-item "Find Reference Updates" review session.
#[derive(Debug, Clone)]
pub struct ReferenceUpdateSession {
    pub generation: u64,
    pub active: bool,
    pub total: usize,
    pub completed: usize,
    pub current_title: String,
    pub entries: Vec<ReferenceUpdateEntry>,
    pub cursor: usize,
    pub applied_count: usize,
    pub upgraded_count: usize,
}

impl ReferenceUpdateSession {
    pub fn current_entry(&self) -> Option<&ReferenceUpdateEntry> {
        self.entries.get(self.cursor)
    }

    pub fn current_entry_mut(&mut self) -> Option<&mut ReferenceUpdateEntry> {
        self.entries.get_mut(self.cursor)
    }

    pub fn items_with_updates(&self) -> usize {
        self.entries.iter().filter(|e| e.has_changes()).count()
    }

    pub fn pending_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_pending_review()).count()
    }

    pub fn has_next(&self) -> bool {
        self.cursor + 1 < self.entries.len()
    }

    pub fn has_prev(&self) -> bool {
        self.cursor > 0
    }
}

struct LookupInput {
    item_key: String,
    title: String,
    data: Map<String, Value>,
}

fn resolve_regular_item_keys(st: &AppState, keys: &[String]) -> Vec<LookupInput> {
    resolve_regular_item_keys_from_db(&*st.db, keys)
}

fn resolve_regular_item_keys_from_db(
    db: &dyn zn_base::traits::SqlBackend,
    keys: &[String],
) -> Vec<LookupInput> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw_key in keys {
        let Ok(Some(detail)) = get_item_detail(db, raw_key) else {
            continue;
        };
        let item_type = detail
            .data
            .get("itemType")
            .and_then(Value::as_str)
            .unwrap_or("");
        let resolved_detail = if matches!(item_type, "attachment" | "note" | "annotation") {
            let parent_key = detail
                .data
                .get("parentItem")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            match parent_key.and_then(|pk| get_item_detail(db, pk).ok().flatten()) {
                Some(parent) => parent,
                None => continue,
            }
        } else {
            detail
        };

        let resolved_type = resolved_detail
            .data
            .get("itemType")
            .and_then(Value::as_str)
            .unwrap_or("");
        if matches!(resolved_type, "attachment" | "note" | "annotation") {
            continue;
        }
        let key = resolved_detail
            .data
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if key.is_empty() || !seen.insert(key.clone()) {
            continue;
        }
        let title = resolved_detail
            .data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        out.push(LookupInput {
            item_key: key,
            title,
            data: resolved_detail.data,
        });
    }
    out
}

fn default_selected_fields(proposal: &ReferenceUpdateProposal) -> HashSet<String> {
    proposal
        .diffs
        .iter()
        .filter(|d| d.selected_by_default)
        .map(|d| d.field.clone())
        .collect()
}

fn check_one_off_ui(
    input: &LookupInput,
    http: Option<&(dyn zn_base::traits::HttpBackend + Send + Sync)>,
    opts: &ReferenceUpdateOptions,
) -> Result<ReferenceUpdateProposal, String> {
    let Some(http) = http else {
        return Err("Online reference update checks are not available in this build.".to_owned());
    };
    find_reference_updates(http, &input.data, opts).map_err(|e| e.to_string())
}

impl AppState {
    /// Check one or more library items off the UI thread for updated scholarly metadata
    /// and preprint → published journal upgrades, opening the review dialog.
    pub fn find_reference_updates(&mut self, item_keys: Vec<String>, cx: &mut Context<Self>) {
        if !self.guard_writable(cx) {
            return;
        }
        let inputs = resolve_regular_item_keys(self, &item_keys);
        if inputs.is_empty() {
            self.toast(
                "Select a reference item to check for updates",
                None,
                ToastKind::Info,
                cx,
            );
            return;
        }

        let using_hook = self.metadata_http_hook.is_some();
        let http: Option<MetadataHttpHook> = if let Some(ref hook) = self.metadata_http_hook {
            Some(Arc::clone(hook))
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            {
                Some(Arc::new(zn_services::UreqHttpBackend::web()))
            }
            #[cfg(target_arch = "wasm32")]
            {
                None
            }
        };

        let opts = ReferenceUpdateOptions {
            mailto: None,
            net: if using_hook {
                NetOptions {
                    timeout_ms: 5_000,
                    retries: 0,
                    backoff_ms: 0,
                }
            } else {
                NetOptions {
                    timeout_ms: 15_000,
                    retries: 1,
                    backoff_ms: 400,
                }
            },
        };

        self.reference_updates_generation = self.reference_updates_generation.wrapping_add(1);
        let generation = self.reference_updates_generation;
        let total = inputs.len();
        let first_title = inputs[0].title.clone();

        self.reference_updates = Some(ReferenceUpdateSession {
            generation,
            active: true,
            total,
            completed: 0,
            current_title: first_title,
            entries: Vec::with_capacity(total),
            cursor: 0,
            applied_count: 0,
            upgraded_count: 0,
        });
        self.open_dialog = Some(ActiveDialog::ReferenceUpdates);
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            for input in inputs {
                let title_for_ui = input.title.clone();
                let keep_going = this
                    .update(cx, |st, cx| {
                        let Some(ref mut sess) = st.reference_updates else {
                            return false;
                        };
                        if sess.generation != generation {
                            return false;
                        }
                        sess.current_title = title_for_ui;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }

                let http_bg = http.clone();
                let opts_bg = opts.clone();
                let (input, result) = cx
                    .background_executor()
                    .spawn(async move {
                        let res = check_one_off_ui(&input, http_bg.as_deref(), &opts_bg);
                        (input, res)
                    })
                    .await;

                let still_live = this
                    .update(cx, |st, cx| {
                        let Some(ref mut sess) = st.reference_updates else {
                            return false;
                        };
                        if sess.generation != generation {
                            return false;
                        }
                        let entry = match result {
                            Ok(proposal) => {
                                let selected_fields = default_selected_fields(&proposal);
                                ReferenceUpdateEntry {
                                    item_key: input.item_key,
                                    current_data: input.data,
                                    proposal,
                                    selected_fields,
                                    applied: false,
                                    skipped: false,
                                    error: None,
                                }
                            }
                            Err(err) => ReferenceUpdateEntry {
                                item_key: input.item_key.clone(),
                                current_data: input.data,
                                proposal: ReferenceUpdateProposal {
                                    item_key: input.item_key,
                                    item_title: input.title,
                                    sources: Vec::new(),
                                    preprint_upgrade: None,
                                    diffs: Vec::new(),
                                    matched_metadata: Map::new(),
                                    status: UpdateCheckStatus::NotFound,
                                },
                                selected_fields: HashSet::new(),
                                applied: false,
                                skipped: false,
                                error: Some(err),
                            },
                        };
                        sess.entries.push(entry);
                        sess.completed += 1;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !still_live {
                    return;
                }
            }

            let _ = this.update(cx, |st, cx| {
                let Some(ref mut sess) = st.reference_updates else {
                    return;
                };
                if sess.generation != generation {
                    return;
                }
                sess.active = false;
                sess.current_title.clear();
                if let Some(first_with_diff) = sess.entries.iter().position(|e| e.has_changes()) {
                    sess.cursor = first_with_diff;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_reference_update_field(&mut self, field: &str, cx: &mut Context<Self>) {
        if let Some(ref mut sess) = self.reference_updates
            && let Some(entry) = sess.current_entry_mut()
            && !entry.applied
        {
            if !entry.selected_fields.remove(field) {
                entry.selected_fields.insert(field.to_owned());
            }
            cx.notify();
        }
    }

    pub fn select_all_reference_update_fields(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mut sess) = self.reference_updates
            && let Some(entry) = sess.current_entry_mut()
            && !entry.applied
        {
            entry.selected_fields = entry
                .proposal
                .diffs
                .iter()
                .map(|d| d.field.clone())
                .collect();
            cx.notify();
        }
    }

    pub fn select_missing_only_reference_update_fields(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mut sess) = self.reference_updates
            && let Some(entry) = sess.current_entry_mut()
            && !entry.applied
        {
            entry.selected_fields = entry
                .proposal
                .diffs
                .iter()
                .filter(|d| {
                    matches!(
                        d.change_kind,
                        ChangeKind::Added | ChangeKind::PreprintUpgrade
                    )
                })
                .map(|d| d.field.clone())
                .collect();
            cx.notify();
        }
    }

    pub fn deselect_all_reference_update_fields(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mut sess) = self.reference_updates
            && let Some(entry) = sess.current_entry_mut()
            && !entry.applied
        {
            entry.selected_fields.clear();
            cx.notify();
        }
    }

    pub fn next_reference_update_item(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mut sess) = self.reference_updates
            && sess.cursor + 1 < sess.entries.len()
        {
            sess.cursor += 1;
            cx.notify();
        }
    }

    pub fn prev_reference_update_item(&mut self, cx: &mut Context<Self>) {
        if let Some(ref mut sess) = self.reference_updates
            && sess.cursor > 0
        {
            sess.cursor -= 1;
            cx.notify();
        }
    }

    pub fn skip_current_reference_update(&mut self, cx: &mut Context<Self>) {
        let should_finish = if let Some(ref mut sess) = self.reference_updates {
            if let Some(entry) = sess.current_entry_mut() {
                entry.skipped = true;
            }
            if let Some(next_idx) = sess
                .entries
                .iter()
                .enumerate()
                .skip(sess.cursor + 1)
                .find(|(_, e)| e.is_pending_review())
                .map(|(i, _)| i)
            {
                sess.cursor = next_idx;
                false
            } else {
                sess.pending_count() == 0 && !sess.active
            }
        } else {
            false
        };

        if should_finish {
            self.finish_reference_updates_session(cx);
        } else {
            cx.notify();
        }
    }

    /// Apply selected field diffs for the current item in the review session.
    /// When `selected_diffs` is `Some`, uses those field keys instead of the entry's current selection.
    pub fn apply_reference_updates(
        &mut self,
        selected_diffs: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.guard_writable(cx) {
            return false;
        }
        let Some((cursor, item_key, current_data, proposal, selected, is_upgrade)) =
            self.reference_updates.as_ref().and_then(|sess| {
                let entry = sess.current_entry()?;
                if entry.applied {
                    return None;
                }
                let fields: HashSet<String> = match selected_diffs {
                    Some(list) => list.into_iter().collect(),
                    None => entry.selected_fields.clone(),
                };
                Some((
                    sess.cursor,
                    entry.item_key.clone(),
                    entry.current_data.clone(),
                    entry.proposal.clone(),
                    fields,
                    entry.proposal.preprint_upgrade.is_some(),
                ))
            })
        else {
            return false;
        };

        if selected.is_empty() {
            self.toast("Select at least one field to update", None, ToastKind::Info, cx);
            return false;
        }

        let patch = build_update_patch(&current_data, &proposal, &selected);
        if patch.is_empty() {
            self.toast("No changes to apply", None, ToastKind::Info, cx);
            return false;
        }

        let updated_detail = match patch_item(&*self.db, &item_key, &patch) {
            Ok(detail) => detail,
            Err(err) => {
                self.toast(
                    "Could not apply reference updates",
                    Some(err.to_string()),
                    ToastKind::Error,
                    cx,
                );
                return false;
            }
        };

        self.reindex_item(&item_key);
        self.services.acknowledge_db_self_write();
        self.reload_all_sync();
        self.load_selected_detail_sync();

        let field_count = selected.len();
        let (is_single, all_done, single_title) = if let Some(ref mut sess) = self.reference_updates
        {
            if let Some(entry) = sess.entries.get_mut(cursor) {
                entry.applied = true;
                entry.current_data = updated_detail.data;
            }
            sess.applied_count += 1;
            if is_upgrade {
                sess.upgraded_count += 1;
            }
            let single = sess.total == 1;
            let title = proposal.item_title.clone();
            if !single
                && let Some(next_idx) = sess
                    .entries
                    .iter()
                    .enumerate()
                    .skip(cursor + 1)
                    .find(|(_, e)| e.is_pending_review())
                    .or_else(|| {
                        sess.entries
                            .iter()
                            .enumerate()
                            .find(|(_, e)| e.is_pending_review())
                    })
                    .map(|(i, _)| i)
            {
                sess.cursor = next_idx;
            }
            let done = !sess.active && sess.pending_count() == 0;
            (single, done, title)
        } else {
            (true, true, proposal.item_title)
        };

        if is_single {
            self.close_reference_updates(cx);
            let toast_title = if is_upgrade {
                "Upgraded preprint to published article".to_owned()
            } else {
                format!(
                    "Updated {field_count} {}",
                    if field_count == 1 { "field" } else { "fields" }
                )
            };
            let desc = (!single_title.is_empty()).then_some(single_title);
            self.toast(toast_title, desc, ToastKind::Success, cx);
        } else if all_done {
            self.finish_reference_updates_session(cx);
        } else {
            cx.notify();
        }
        true
    }

    /// Apply currently selected fields across all remaining unapplied items in a batch session.
    pub fn apply_all_reference_updates(&mut self, cx: &mut Context<Self>) -> usize {
        if !self.guard_writable(cx) {
            return 0;
        }
        let pending_indices: Vec<usize> = self
            .reference_updates
            .as_ref()
            .map(|sess| {
                sess.entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.is_pending_review() && e.selected_count() > 0)
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();

        let mut applied_now = 0usize;
        for idx in pending_indices {
            let Some((item_key, current_data, proposal, selected, is_upgrade)) =
                self.reference_updates.as_ref().and_then(|sess| {
                    let e = sess.entries.get(idx)?;
                    Some((
                        e.item_key.clone(),
                        e.current_data.clone(),
                        e.proposal.clone(),
                        e.selected_fields.clone(),
                        e.proposal.preprint_upgrade.is_some(),
                    ))
                })
            else {
                continue;
            };
            let patch = build_update_patch(&current_data, &proposal, &selected);
            if patch.is_empty() {
                continue;
            }
            if let Ok(detail) = patch_item(&*self.db, &item_key, &patch) {
                self.reindex_item(&item_key);
                applied_now += 1;
                if let Some(ref mut sess) = self.reference_updates {
                    if let Some(e) = sess.entries.get_mut(idx) {
                        e.applied = true;
                        e.current_data = detail.data;
                    }
                    sess.applied_count += 1;
                    if is_upgrade {
                        sess.upgraded_count += 1;
                    }
                }
            }
        }

        if applied_now > 0 {
            self.services.acknowledge_db_self_write();
            self.reload_all_sync();
            self.load_selected_detail_sync();
        }
        self.finish_reference_updates_session(cx);
        applied_now
    }

    fn finish_reference_updates_session(&mut self, cx: &mut Context<Self>) {
        let summary = self
            .reference_updates
            .as_ref()
            .map(|s| (s.applied_count, s.upgraded_count, s.total));
        self.close_reference_updates(cx);
        if let Some((applied, upgraded, _total)) = summary
            && applied > 0
        {
            let title = format!(
                "Updated {applied} {}",
                if applied == 1 {
                    "reference"
                } else {
                    "references"
                }
            );
            let desc = if upgraded > 0 {
                Some(format!(
                    "{upgraded} {} upgraded to published version",
                    if upgraded == 1 {
                        "preprint"
                    } else {
                        "preprints"
                    }
                ))
            } else {
                None
            };
            self.toast(title, desc, ToastKind::Success, cx);
        }
    }

    pub fn close_reference_updates(&mut self, cx: &mut Context<Self>) {
        self.reference_updates_generation = self.reference_updates_generation.wrapping_add(1);
        self.reference_updates = None;
        if matches!(self.open_dialog, Some(ActiveDialog::ReferenceUpdates)) {
            self.open_dialog = None;
        }
        cx.notify();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use serde_json::json;
    use zn_base::error::CoreResult;
    use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
    use zn_db::db::collections::{CreateCollectionOptions, create_collection};
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::libraries::USER_LIBRARY;
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    struct StubHttp {
        routes: Vec<(String, Value)>,
    }

    impl StubHttp {
        fn new() -> Self {
            Self { routes: Vec::new() }
        }
        fn json(mut self, needle: &str, body: Value) -> Self {
            self.routes.push((needle.to_owned(), body));
            self
        }
    }

    impl HttpBackend for StubHttp {
        fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
            for (needle, body) in &self.routes {
                if req.url.contains(needle) {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: body.to_string().into_bytes(),
                    });
                }
            }
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }

    fn fast_opts() -> ReferenceUpdateOptions {
        ReferenceUpdateOptions {
            mailto: None,
            net: NetOptions {
                timeout_ms: 2_000,
                retries: 0,
                backoff_ms: 0,
            },
        }
    }

    #[test]
    fn single_item_preprint_upgrade_preserves_collections_tags_children_and_citekey() {
        let db = RusqliteBackend::open_library(":memory:").expect("in-memory db");
        let col = create_collection(
            &db,
            "Liver Studies",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .expect("create collection");

        let preprint_data = json!({
            "itemType": "preprint",
            "title": "Organoids in Hepatology",
            "DOI": "10.1101/2023.04.10.536200",
            "url": "https://www.biorxiv.org/content/10.1101/2023.04.10.536200v1",
            "date": "2023-04-10",
            "citationKey": "smith2023organoids",
            "extra": "Citation Key: smith2023organoids",
            "collections": [col.key],
            "tags": [{ "tag": "hepatology" }, { "tag": "priority" }]
        });
        let created = create_item(
            &db,
            preprint_data.as_object().unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("create preprint");
        let key = created.data.get("key").and_then(Value::as_str).unwrap().to_owned();

        // Add child note and child PDF attachment.
        let note_data = json!({
            "itemType": "note",
            "parentItem": key,
            "note": "<p>Important clinical insight</p>"
        });
        create_item(&db, note_data.as_object().unwrap(), Some(USER_LIBRARY), CreateItemOptions::default())
            .expect("create child note");

        let pdf_data = json!({
            "itemType": "attachment",
            "parentItem": key,
            "linkMode": "imported_file",
            "contentType": "application/pdf",
            "title": "organoids.pdf",
            "filename": "organoids.pdf"
        });
        create_item(&db, pdf_data.as_object().unwrap(), Some(USER_LIBRARY), CreateItemOptions::default())
            .expect("create child pdf");

        let http = StubHttp::new()
            .json(
                "api.crossref.org/works/10.1101/2023.04.10.536200",
                json!({
                    "message": {
                        "type": "posted-content",
                        "DOI": "10.1101/2023.04.10.536200",
                        "relation": {
                            "is-preprint-of": [{ "id-type": "doi", "id": "10.1053/j.gastro.2024.02.011" }]
                        }
                    }
                }),
            )
            .json(
                "api.crossref.org/works/10.1053/j.gastro.2024.02.011",
                json!({
                    "message": {
                        "type": "journal-article",
                        "DOI": "10.1053/j.gastro.2024.02.011",
                        "title": ["Organoids in Hepatology"],
                        "container-title": ["Gastroenterology"],
                        "volume": "166",
                        "issue": "6",
                        "page": "1120-1135",
                        "ISSN": ["0016-5085"],
                        "issued": { "date-parts": [[2024, 6, 1]] }
                    }
                }),
            );

        let inputs = resolve_regular_item_keys_from_db(&db, std::slice::from_ref(&key));
        assert_eq!(inputs.len(), 1);
        let proposal = check_one_off_ui(&inputs[0], Some(&http), &fast_opts()).expect("check");
        assert_eq!(proposal.status, UpdateCheckStatus::PreprintUpgraded);

        let selected = default_selected_fields(&proposal);
        let patch = build_update_patch(&inputs[0].data, &proposal, &selected);
        let updated = patch_item(&db, &key, &patch).expect("patch_item");

        // Upgraded metadata
        assert_eq!(updated.data.get("itemType").and_then(Value::as_str), Some("journalArticle"));
        assert_eq!(updated.data.get("DOI").and_then(Value::as_str), Some("10.1053/j.gastro.2024.02.011"));
        assert_eq!(updated.data.get("publicationTitle").and_then(Value::as_str), Some("Gastroenterology"));
        assert_eq!(updated.data.get("volume").and_then(Value::as_str), Some("166"));
        assert_eq!(updated.data.get("pages").and_then(Value::as_str), Some("1120-1135"));

        // Preserved preprint provenance & user citation key
        assert_eq!(updated.data.get("citationKey").and_then(Value::as_str), Some("smith2023organoids"));
        let extra = updated.data.get("extra").and_then(Value::as_str).unwrap_or("");
        assert!(extra.contains("Citation Key: smith2023organoids"));
        assert!(extra.contains("Preprint-DOI: 10.1101/2023.04.10.536200"));

        // Preserved collections, tags, child note, and child PDF attachment
        assert_eq!(updated.collections, vec![col.key]);
        let tag_names: Vec<&str> = updated.tags.iter().map(|t| t.tag.as_str()).collect();
        assert!(tag_names.contains(&"hepatology"));
        assert!(tag_names.contains(&"priority"));
        assert_eq!(updated.children.len(), 2);
        assert!(updated.children.iter().any(|c| c.item_type == "note"));
        assert!(updated.children.iter().any(|c| c.item_type == "attachment"));
    }

    #[test]
    fn batch_check_and_apply_updates_multiple_items_cleanly() {
        let db = RusqliteBackend::open_library(":memory:").expect("in-memory db");
        let a = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Paper Alpha",
                "DOI": "10.1000/alpha"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .unwrap();
        let b = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Paper Beta",
                "DOI": "10.1000/beta"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .unwrap();

        let key_a = a.data["key"].as_str().unwrap().to_owned();
        let key_b = b.data["key"].as_str().unwrap().to_owned();

        let http = StubHttp::new()
            .json(
                "api.crossref.org/works/10.1000/alpha",
                json!({
                    "message": {
                        "type": "journal-article",
                        "DOI": "10.1000/alpha",
                        "title": ["Paper Alpha"],
                        "container-title": ["Nature Medicine"],
                        "volume": "30",
                        "page": "10-20"
                    }
                }),
            )
            .json(
                "api.crossref.org/works/10.1000/beta",
                json!({
                    "message": {
                        "type": "journal-article",
                        "DOI": "10.1000/beta",
                        "title": ["Paper Beta"],
                        "container-title": ["Science"],
                        "volume": "384",
                        "page": "55-61"
                    }
                }),
            );

        let inputs = resolve_regular_item_keys_from_db(&db, &[key_a.clone(), key_b.clone()]);
        assert_eq!(inputs.len(), 2);

        for inp in &inputs {
            let prop = check_one_off_ui(inp, Some(&http), &fast_opts()).expect("check");
            let sel = default_selected_fields(&prop);
            let patch = build_update_patch(&inp.data, &prop, &sel);
            patch_item(&db, &inp.item_key, &patch).expect("patch");
        }

        let after_a = get_item_detail(&db, &key_a).unwrap().unwrap();
        let after_b = get_item_detail(&db, &key_b).unwrap().unwrap();
        assert_eq!(after_a.data["publicationTitle"], "Nature Medicine");
        assert_eq!(after_a.data["volume"], "30");
        assert_eq!(after_b.data["publicationTitle"], "Science");
        assert_eq!(after_b.data["volume"], "384");
    }
}
