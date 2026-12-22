//! Persistent citeproc-rs document sessions (`ZincDocSession`): after every step in an edit
//! sequence (open, insert at start/middle/end, replace with locator/prefix/suffix/suppress-author,
//! add new item, move, remove, update item metadata, change uncited), the session's accumulated
//! citation texts and bibliography must match a fresh full `format_document_once` of the same
//! document state, with `rebuilt == false` on every incremental edit.

use std::collections::HashMap;

use serde_json::{Value, json};
use zn_cite_runtime::{
    BibliographyDetail, CiteRuntime, CiteSessionErrorKind, CiteSessionKey, CiteSessionUpdate,
    ClusterRef, session_error_kind,
};
use zn_cite_format::{CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntimeEngine};

const APA: &str = include_str!("fixtures/apa.csl");
const VANCOUVER: &str = include_str!("fixtures/vancouver.csl");
const CHICAGO_NOTE: &str = include_str!("fixtures/chicago-note.csl");

const STYLES: [(&str, &str, bool); 3] = [
    ("apa", APA, false),
    ("vancouver", VANCOUVER, false),
    ("chicago-note", CHICAGO_NOTE, true),
];

/// Corpus with colliding surnames and years (`smith_a` / `smith_b` for 2020a/2020b year-suffix
/// disambiguation, `smith_c` for given-name disambiguation) alongside distinct authors.
fn base_items() -> Vec<Value> {
    vec![
        json!({
            "id": "smith_a",
            "type": "article-journal",
            "title": "Alpha outcomes in liver recovery",
            "author": [{ "family": "Smith", "given": "Jane" }],
            "container-title": "Journal of Tests",
            "volume": "12",
            "issue": "1",
            "page": "10-20",
            "issued": { "date-parts": [[2020]] }
        }),
        json!({
            "id": "smith_b",
            "type": "article-journal",
            "title": "Beta outcomes in liver recovery",
            "author": [{ "family": "Smith", "given": "Jane" }],
            "container-title": "Journal of Tests",
            "volume": "12",
            "issue": "2",
            "page": "30-40",
            "issued": { "date-parts": [[2020]] }
        }),
        json!({
            "id": "smith_c",
            "type": "article-journal",
            "title": "Gamma methods in surgical care",
            "author": [{ "family": "Smith", "given": "John" }],
            "container-title": "Journal of Tests",
            "volume": "14",
            "page": "50-60",
            "issued": { "date-parts": [[2020]] }
        }),
        json!({
            "id": "jones",
            "type": "book",
            "title": "Transplantation protocols",
            "author": [{ "family": "Jones", "given": "Alan B." }],
            "publisher": "Test Press",
            "publisher-place": "London",
            "issued": { "date-parts": [[2019]] }
        }),
        json!({
            "id": "brown",
            "type": "article-journal",
            "title": "Enhanced recovery pathways",
            "author": [
                { "family": "Brown", "given": "Mary" },
                { "family": "Patel", "given": "Ravi" }
            ],
            "container-title": "Surgical Review",
            "volume": "7",
            "page": "100-112",
            "issued": { "date-parts": [[2021]] }
        }),
        json!({
            "id": "lee",
            "type": "book",
            "title": "Long-term follow-up studies",
            "author": [{ "family": "Lee", "given": "Kim" }],
            "publisher": "Academic House",
            "publisher-place": "Boston",
            "issued": { "date-parts": [[2018]] }
        }),
    ]
}

fn extra_zhao_item() -> Value {
    json!({
        "id": "zhao",
        "type": "article-journal",
        "title": "Freshly added multicentre cohort",
        "author": [{ "family": "Zhao", "given": "Wei" }],
        "container-title": "Clinical Trials",
        "volume": "9",
        "page": "1-15",
        "issued": { "date-parts": [[2022]] }
    })
}

struct DocState {
    note: bool,
    format: CiteOutputFormat,
    items: Vec<Value>,
    clusters: Vec<CiteCluster>,
    uncited: Vec<String>,
    texts: HashMap<String, String>,
}

impl DocState {
    fn new(note: bool, format: CiteOutputFormat, items: Vec<Value>, clusters: Vec<CiteCluster>) -> Self {
        Self {
            note,
            format,
            items,
            clusters,
            uncited: Vec::new(),
            texts: HashMap::new(),
        }
    }

    fn clusters_with_notes(&self) -> Vec<CiteCluster> {
        self.clusters
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut out = c.clone();
                out.note_index = self.note.then_some(i as u32 + 1);
                out
            })
            .collect()
    }

    fn cluster_with_note(&self, at: usize) -> CiteCluster {
        let mut c = self.clusters[at].clone();
        c.note_index = self.note.then_some(at as u32 + 1);
        c
    }

    fn ctx(&self) -> Vec<ClusterRef> {
        self.clusters
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id.clone(), if self.note { i as u32 + 1 } else { 0 }))
            .collect()
    }

    fn apply_open(&mut self, out: &CiteSessionUpdate, label: &str) {
        assert_eq!(out.engine_used, CiteRuntimeEngine::CiteprocRs, "{label}");
        assert!(!out.rebuilt, "{label}: expected persistent open (rebuilt == false)");
        assert_eq!(out.citation_count, self.clusters.len(), "{label}");
        let open_cites = out
            .citations
            .as_ref()
            .unwrap_or_else(|| panic!("{label}: session_open returned no citations"));
        assert_eq!(open_cites.len(), self.clusters.len(), "{label}");
        self.texts.clear();
        for (c, text) in self.clusters.iter().zip(open_cites.iter()) {
            self.texts.insert(c.id.clone(), text.clone());
        }
        assert_eq!(out.changes.len(), self.clusters.len(), "{label}");
        for ch in &out.changes {
            assert_eq!(self.clusters[ch.index].id, ch.id, "{label}: change index mismatch");
            assert_eq!(open_cites[ch.index], ch.text, "{label}: change text mismatch");
        }
    }

    fn apply_edit(&mut self, out: &CiteSessionUpdate, label: &str) {
        assert!(!out.rebuilt, "{label}: expected incremental edit (rebuilt == false)");
        self.apply_changes(out, label);
    }

    /// A move reopens the session (see `citations_moved` in cite_session.rs): reported as
    /// rebuilt, still only the citations whose text changed.
    fn apply_reopened_edit(&mut self, out: &CiteSessionUpdate, label: &str) {
        assert!(out.rebuilt, "{label}: expected the session to be reopened (rebuilt == true)");
        self.apply_changes(out, label);
    }

    fn apply_changes(&mut self, out: &CiteSessionUpdate, label: &str) {
        assert_eq!(out.engine_used, CiteRuntimeEngine::CiteprocRs, "{label}");
        assert_eq!(out.citation_count, self.clusters.len(), "{label}");
        for ch in &out.changes {
            assert!(
                ch.index < self.clusters.len(),
                "{label}: change index {} out of bounds (len {})",
                ch.index,
                self.clusters.len()
            );
            assert_eq!(
                self.clusters[ch.index].id, ch.id,
                "{label}: change index {} points to {}, expected {}",
                ch.index, self.clusters[ch.index].id, ch.id
            );
            self.texts.insert(ch.id.clone(), ch.text.clone());
        }
        for id in &out.removed {
            self.texts.remove(id);
        }
    }

    fn accumulated_citations(&self) -> Vec<String> {
        self.clusters
            .iter()
            .map(|c| {
                self.texts
                    .get(&c.id)
                    .cloned()
                    .unwrap_or_else(|| format!("<missing:{}>", c.id))
            })
            .collect()
    }

    fn assert_matches_full(
        &self,
        rt: &CiteRuntime,
        key: &CiteSessionKey,
        style_xml: &str,
        step_out: &CiteSessionUpdate,
        want_bibliography: bool,
        label: &str,
    ) {
        let ref_key = CiteSessionKey::new("reference", style_xml, None, self.format);
        let full = rt
            .format_document_once(
                &ref_key,
                CiteRuntimeEngine::CiteprocRs,
                &self.items,
                &self.clusters_with_notes(),
                &self.uncited,
                true,
            )
            .unwrap_or_else(|e| panic!("{label}: format_document_once failed: {e:#}"));
        let want_cites = full
            .citations
            .expect("format_document_once always returns citations");
        let want_bib = full.bibliography.unwrap_or_default();
        let want_detail: Option<BibliographyDetail> = full.bibliography_detail;

        // 1. Accumulated citation texts (open's citations updated only by each step's `changes`).
        assert_eq!(
            self.accumulated_citations(),
            want_cites,
            "{label}: accumulated citations diverged from full format"
        );

        // 2. Session's own `session_citations` list.
        let got_session_cites: Vec<(String, String)> = rt
            .session_citations(key)
            .unwrap_or_else(|e| panic!("{label}: session_citations failed: {e:#}"));
        let want_pairs: Vec<(String, String)> = self
            .clusters
            .iter()
            .map(|c| c.id.clone())
            .zip(want_cites)
            .collect();
        assert_eq!(
            got_session_cites, want_pairs,
            "{label}: session_citations diverged from full format"
        );

        // 3. Bibliography returned inline when requested, or omitted when not requested.
        if want_bibliography {
            assert_eq!(
                step_out.bibliography.as_deref(),
                Some(want_bib.as_str()),
                "{label}: inline bibliography diverged from full format"
            );
            assert_eq!(
                step_out.bibliography_detail, want_detail,
                "{label}: inline bibliography_detail diverged from full format"
            );
        } else {
            assert_eq!(
                step_out.bibliography, None,
                "{label}: bibliography should be None when not requested"
            );
            assert_eq!(
                step_out.bibliography_detail, None,
                "{label}: bibliography_detail should be None when not requested"
            );
        }

        // 4. On-demand bibliography & detail (exercises `ZincDocSession::bibliography()` when dirty).
        let got_bib = rt
            .session_bibliography(key)
            .unwrap_or_else(|e| panic!("{label}: session_bibliography failed: {e:#}"));
        assert_eq!(
            got_bib, want_bib,
            "{label}: session_bibliography diverged from full format"
        );
        let got_detail = rt
            .session_bibliography_detail(key)
            .unwrap_or_else(|e| panic!("{label}: session_bibliography_detail failed: {e:#}"));
        assert_eq!(
            got_detail, want_detail,
            "{label}: session_bibliography_detail diverged from full format"
        );
    }
}

fn run_edit_sequence(style_name: &str, style_xml: &str, note: bool, format: CiteOutputFormat) {
    let rt = CiteRuntime::new();
    let key = CiteSessionKey::new(
        &format!("rs-seq-{style_name}-{format:?}"),
        style_xml,
        None,
        format,
    );
    let initial_clusters = vec![
        CiteCluster::from_ids("k0", &["smith_a".to_owned()]),
        CiteCluster::from_ids("k1", &["jones".to_owned()]),
    ];
    let mut doc = DocState::new(note, format, base_items(), initial_clusters);

    // Step 0: open document.
    let label = format!("{style_name}/{format:?} step 0 (open)");
    let open = rt
        .session_open(
            &key,
            CiteRuntimeEngine::CiteprocRs,
            &doc.items,
            &doc.clusters_with_notes(),
            &doc.uncited,
            true,
        )
        .unwrap_or_else(|e| panic!("{label}: session_open failed: {e:#}"));
    doc.apply_open(&open, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &open, true, &label);

    // Step 1: insert at end (introduces colliding Smith 2020b -> Smith 2020a/2020b disambiguation).
    let label = format!("{style_name}/{format:?} step 1 (insert at end, Smith 2020b)");
    let at = doc.clusters.len();
    doc.clusters
        .push(CiteCluster::from_ids("k2", &["smith_b".to_owned()]));
    let ctx = doc.ctx();
    let out = rt
        .session_update_citation(
            &key,
            &doc.cluster_with_note(at),
            &ctx[..at],
            &ctx[at + 1..],
            &[],
            false,
        )
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, false, &label);

    // Step 2: insert at start (renumbers numeric citations and shifts all note numbers).
    let label = format!("{style_name}/{format:?} step 2 (insert at start)");
    doc.clusters
        .insert(0, CiteCluster::from_ids("k_start", &["brown".to_owned()]));
    let ctx = doc.ctx();
    let out = rt
        .session_update_citation(
            &key,
            &doc.cluster_with_note(0),
            &ctx[..0],
            &ctx[1..],
            &[],
            true,
        )
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, true, &label);

    // Step 3: insert in middle with multi-item cluster including another Smith (given-name clash).
    let label = format!("{style_name}/{format:?} step 3 (insert in middle)");
    let mid = 2;
    doc.clusters.insert(
        mid,
        CiteCluster::from_ids("k_mid", &["smith_a".to_owned(), "smith_c".to_owned()]),
    );
    let ctx = doc.ctx();
    let out = rt
        .session_update_citation(
            &key,
            &doc.cluster_with_note(mid),
            &ctx[..mid],
            &ctx[mid + 1..],
            &[],
            false,
        )
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, false, &label);

    // Step 4: replace existing cluster with locator, label, prefix, and suffix.
    let label = format!("{style_name}/{format:?} step 4 (replace with locator/prefix/suffix)");
    let pos_k1 = doc
        .clusters
        .iter()
        .position(|c| c.id == "k1")
        .expect("k1 present");
    doc.clusters[pos_k1] = CiteCluster {
        id: "k1".to_owned(),
        items: vec![CiteClusterItem {
            id: "jones".to_owned(),
            locator: Some("42-45".to_owned()),
            label: Some("page".to_owned()),
            prefix: Some("see".to_owned()),
            suffix: Some("for background".to_owned()),
            suppress_author: false,
            author_only: false,
        }],
        note_index: None,
        unsorted: false,
    };
    let ctx = doc.ctx();
    let out = rt
        .session_update_citation(
            &key,
            &doc.cluster_with_note(pos_k1),
            &ctx[..pos_k1],
            &ctx[pos_k1 + 1..],
            &[],
            true,
        )
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, true, &label);

    // Step 5: replace existing cluster with suppress-author + locator.
    let label = format!("{style_name}/{format:?} step 5 (replace with suppress-author)");
    let pos_k2 = doc
        .clusters
        .iter()
        .position(|c| c.id == "k2")
        .expect("k2 present");
    doc.clusters[pos_k2] = CiteCluster {
        id: "k2".to_owned(),
        items: vec![CiteClusterItem {
            id: "smith_b".to_owned(),
            locator: Some("12".to_owned()),
            label: Some("page".to_owned()),
            prefix: None,
            suffix: None,
            suppress_author: true,
            author_only: false,
        }],
        note_index: None,
        unsorted: false,
    };
    let ctx = doc.ctx();
    let out = rt
        .session_update_citation(
            &key,
            &doc.cluster_with_note(pos_k2),
            &ctx[..pos_k2],
            &ctx[pos_k2 + 1..],
            &[],
            false,
        )
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, false, &label);

    // Step 6: insert cluster citing a brand-new item sent inline via `items`.
    let label = format!("{style_name}/{format:?} step 6 (insert with new item)");
    let zhao = extra_zhao_item();
    doc.items.push(zhao.clone());
    let at = doc.clusters.len();
    doc.clusters
        .push(CiteCluster::from_ids("k_new", &["zhao".to_owned()]));
    let ctx = doc.ctx();
    let out = rt
        .session_update_citation(
            &key,
            &doc.cluster_with_note(at),
            &ctx[..at],
            &ctx[at + 1..],
            std::slice::from_ref(&zhao),
            true,
        )
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, true, &label);

    // Step 7: move a cluster earlier in the document (changes first-citation / note positions).
    let label = format!("{style_name}/{format:?} step 7 (move cluster)");
    let from = doc
        .clusters
        .iter()
        .position(|c| c.id == "k2")
        .expect("k2 present");
    let moved = doc.clusters.remove(from);
    let to = 1;
    doc.clusters.insert(to, moved);
    let ctx = doc.ctx();
    let out = rt
        .session_update_citation(
            &key,
            &doc.cluster_with_note(to),
            &ctx[..to],
            &ctx[to + 1..],
            &[],
            false,
        )
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_reopened_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, false, &label);

    // Step 8: remove the colliding `k2` cluster (drops Smith 2020a/2020b disambiguation & renumbers).
    let label = format!("{style_name}/{format:?} step 8 (remove k2)");
    let pos_k2 = doc
        .clusters
        .iter()
        .position(|c| c.id == "k2")
        .expect("k2 present");
    doc.clusters.remove(pos_k2);
    let ctx = doc.ctx();
    let out = rt
        .session_remove_citations(&key, &["k2".to_owned()], Some(&ctx), true)
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    assert_eq!(out.removed, vec!["k2".to_owned()], "{label}");
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, true, &label);

    // Step 9: change an item's data (author/title/year update affecting citations and bibliography).
    let label = format!("{style_name}/{format:?} step 9 (update item data)");
    doc.items[0]["title"] = json!("Alpha outcomes in liver recovery (revised)");
    doc.items[0]["issued"] = json!({ "date-parts": [[2024]] });
    let updated_item = doc.items[0].clone();
    let out = rt
        .session_update_items(&key, std::slice::from_ref(&updated_item), true)
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, true, &label);

    // Step 10: add uncited items (`lee` and `smith_b`).
    let label = format!("{style_name}/{format:?} step 10 (set uncited)");
    doc.uncited = vec!["lee".to_owned(), "smith_b".to_owned()];
    let out = rt
        .session_set_uncited(&key, &doc.uncited, true)
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, true, &label);

    // Step 11: clear uncited items without requesting bibliography inline (tests dirty bib fetch).
    let label = format!("{style_name}/{format:?} step 11 (clear uncited)");
    doc.uncited.clear();
    let out = rt
        .session_set_uncited(&key, &doc.uncited, false)
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, false, &label);

    // Step 12: remove `k_start` (`order: None` for in-text styles; renumbered `order` for notes).
    let label = format!("{style_name}/{format:?} step 12 (remove k_start)");
    let pos_start = doc
        .clusters
        .iter()
        .position(|c| c.id == "k_start")
        .expect("k_start present");
    doc.clusters.remove(pos_start);
    let ctx = doc.ctx();
    let order_arg = note.then_some(ctx.as_slice());
    let out = rt
        .session_remove_citations(&key, &["k_start".to_owned()], order_arg, true)
        .unwrap_or_else(|e| panic!("{label}: failed: {e:#}"));
    assert_eq!(out.removed, vec!["k_start".to_owned()], "{label}");
    doc.apply_edit(&out, &label);
    doc.assert_matches_full(&rt, &key, style_xml, &out, true, &label);

    // Step 13: close the session.
    assert!(rt.session_close(&key), "{style_name}/{format:?}: first close returns true");
    assert!(!rt.session_close(&key), "{style_name}/{format:?}: second close returns false");
    let err = rt.session_bibliography(&key).unwrap_err();
    assert_eq!(
        session_error_kind(&err),
        Some(CiteSessionErrorKind::Missing),
        "{style_name}/{format:?}: closed session must report Missing"
    );
}

#[test]
fn rs_session_matches_full_format_across_styles_and_output_formats() {
    for (name, xml, note) in STYLES {
        for format in [CiteOutputFormat::Html, CiteOutputFormat::Text] {
            run_edit_sequence(name, xml, note, format);
        }
    }
}

#[test]
fn rs_session_disambiguates_renumbers_and_validates_errors() {
    let rt = CiteRuntime::new();
    let items = base_items();

    // APA: Smith 2020 -> Smith 2020a / Smith 2020b -> back to Smith 2020 when second is removed.
    let apa_key = CiteSessionKey::new("rs-disambig", APA, None, CiteOutputFormat::Text);
    let c0 = CiteCluster::from_ids("c0", &["smith_a".to_owned()]);
    let open = rt
        .session_open(
            &apa_key,
            CiteRuntimeEngine::CiteprocRs,
            &items,
            std::slice::from_ref(&c0),
            &[],
            false,
        )
        .unwrap();
    assert!(!open.rebuilt);
    let initial = &open.citations.as_ref().unwrap()[0];
    assert!(
        initial.contains("Smith") && initial.contains("2020") && !initial.contains("2020a"),
        "unexpected single Smith citation: {initial}"
    );

    let c1 = CiteCluster::from_ids("c1", &["smith_b".to_owned()]);
    let upd = rt
        .session_update_citation(&apa_key, &c1, &[("c0".to_owned(), 0)], &[], &[], false)
        .unwrap();
    assert!(!upd.rebuilt);
    assert!(
        upd.changes.iter().any(|ch| ch.id == "c0" && ch.text.contains("2020a")),
        "expected c0 to gain 2020a disambiguation: {:?}",
        upd.changes
    );
    assert!(
        upd.changes.iter().any(|ch| ch.id == "c1" && ch.text.contains("2020b")),
        "expected c1 to get 2020b disambiguation: {:?}",
        upd.changes
    );

    let rem = rt
        .session_remove_citations(&apa_key, &["c1".to_owned()], None, false)
        .unwrap();
    assert!(!rem.rebuilt);
    assert!(
        rem.changes
            .iter()
            .any(|ch| ch.id == "c0" && ch.text.contains("2020") && !ch.text.contains("2020a")),
        "expected c0 to drop 2020a after removing c1: {:?}",
        rem.changes
    );

    let before_bad = rt
        .session_citations(&apa_key)
        .expect("session citations before ZN_SESSION_BAD");
    assert_eq!(before_bad, vec![("c0".to_owned(), initial.clone())]);

    // Duplicate id in update -> ZN_SESSION_BAD (session stays open and unchanged).
    let dup_err = rt
        .session_update_citation(
            &apa_key,
            &c0,
            &[("c0".to_owned(), 0)],
            &[],
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(session_error_kind(&dup_err), Some(CiteSessionErrorKind::Bad));
    let after_bad = rt
        .session_citations(&apa_key)
        .expect("session should stay open after ZN_SESSION_BAD");
    assert_eq!(after_bad, before_bad);

    // Unknown citation in context -> ZN_SESSION_STALE (and session is dropped).
    let stale_err = rt
        .session_update_citation(
            &apa_key,
            &c1,
            &[("unknown".to_owned(), 0)],
            &[],
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(session_error_kind(&stale_err), Some(CiteSessionErrorKind::Stale));
    let after_stale = rt.session_bibliography(&apa_key).unwrap_err();
    assert_eq!(
        session_error_kind(&after_stale),
        Some(CiteSessionErrorKind::Missing)
    );

    // Vancouver: inserting a new item at start renumbers the existing citation from 1 to 2.
    let van_key = CiteSessionKey::new("rs-renum", VANCOUVER, None, CiteOutputFormat::Text);
    let v0 = CiteCluster::from_ids("v0", &["smith_a".to_owned()]);
    let open_v = rt
        .session_open(
            &van_key,
            CiteRuntimeEngine::CiteprocRs,
            &items,
            std::slice::from_ref(&v0),
            &[],
            false,
        )
        .unwrap();
    assert!(open_v.citations.as_ref().unwrap()[0].contains('1'));

    let v_first = CiteCluster::from_ids("v_first", &["jones".to_owned()]);
    let upd_v = rt
        .session_update_citation(&van_key, &v_first, &[], &[("v0".to_owned(), 0)], &[], false)
        .unwrap();
    assert!(!upd_v.rebuilt);
    assert!(
        upd_v.changes.iter().any(|ch| ch.id == "v_first" && ch.index == 0 && ch.text.contains('1')),
        "expected v_first to be (1) at index 0: {:?}",
        upd_v.changes
    );
    assert!(
        upd_v.changes.iter().any(|ch| ch.id == "v0" && ch.index == 1 && ch.text.contains('2')),
        "expected v0 to renumber to (2) at index 1: {:?}",
        upd_v.changes
    );
    rt.session_close(&van_key);
}
