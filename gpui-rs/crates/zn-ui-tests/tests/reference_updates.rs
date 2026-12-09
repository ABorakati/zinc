//! Headless UI and state integration tests for "Find Reference Updates & Preprint → Published Upgrade":
//!
//! * item context menu exposes "Find Reference Updates…" for single and multi-selected regular items;
//! * off-UI-thread `find_reference_updates` upgrades a preprint via mock HTTP (`metadata_http_hook`),
//!   opens `ActiveDialog::ReferenceUpdates`, allows field toggling, and preserves collections, tags,
//!   child notes, child PDF attachments, and citation keys when applying;
//! * multi-item batch lookup & `apply_all_reference_updates` updates multiple references and toasts summary.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext as _, TestAppContext};
use serde_json::{Value, json};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_list::item_context_menu;
use zn_ui_state::{
    ActiveDialog, AppState, MenuAction, PopupMenuItem, ToastKind, UpdateCheckStatus,
};
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture};

struct MockUpdatesHttp;

impl HttpBackend for MockUpdatesHttp {
    fn send(&self, req: HttpRequest) -> CoreResult<HttpResponse> {
        let ok = |v: Value| -> CoreResult<HttpResponse> {
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: v.to_string().into_bytes(),
            })
        };
        if req.url.contains("api.crossref.org/works/10.1101/2023.07.01.547100") {
            ok(json!({
                "message": {
                    "type": "posted-content",
                    "DOI": "10.1101/2023.07.01.547100",
                    "relation": {
                        "is-preprint-of": [{ "id-type": "doi", "id": "10.1038/s41591-024-03001-x" }]
                    }
                }
            }))
        } else if req.url.contains("api.crossref.org/works/10.1038/s41591-024-03001-x") {
            ok(json!({
                "message": {
                    "type": "journal-article",
                    "DOI": "10.1038/s41591-024-03001-x",
                    "title": ["Clinical Genomics at Scale"],
                    "container-title": ["Nature Medicine"],
                    "volume": "30",
                    "issue": "8",
                    "page": "2100-2110",
                    "ISSN": ["1078-8956"],
                    "issued": { "date-parts": [[2024, 8, 1]] }
                }
            }))
        } else if req.url.contains("api.crossref.org/works/10.1000/batch-two") {
            ok(json!({
                "message": {
                    "type": "journal-article",
                    "DOI": "10.1000/batch-two",
                    "title": ["Second Cohort Study"],
                    "container-title": ["The Lancet"],
                    "volume": "403",
                    "issue": "10430",
                    "page": "901-912",
                    "issued": { "date-parts": [[2024, 3, 9]] }
                }
            }))
        } else {
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
            })
        }
    }
}

fn find_menu_action<'a>(items: &'a [PopupMenuItem], label: &str) -> Option<&'a MenuAction> {
    items.iter().find_map(|item| match item {
        PopupMenuItem::Action {
            label: l, action, ..
        } if l == label => Some(action),
        _ => None,
    })
}

#[gpui::test]
fn reference_updates_context_menu_and_single_preprint_upgrade(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("ref-updates-single").expect("empty fixture");
    let (preprint_key, col_key) = {
        let db = fixture.open_db().expect("open db");
        let col = create_collection(
            &db,
            "Genomics",
            None,
            Some(USER_LIBRARY),
            CreateCollectionOptions::default(),
        )
        .expect("col");
        let created = create_item(
            &db,
            json!({
                "itemType": "preprint",
                "title": "Clinical Genomics at Scale",
                "DOI": "10.1101/2023.07.01.547100",
                "url": "https://www.biorxiv.org/content/10.1101/2023.07.01.547100v1",
                "date": "2023-07-01",
                "citationKey": "genomics2023scale",
                "extra": "Citation Key: genomics2023scale",
                "collections": [col.key],
                "tags": [{ "tag": "genomics" }]
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("create preprint");
        let pk = created.data["key"].as_str().unwrap().to_owned();
        create_item(
            &db,
            json!({
                "itemType": "note",
                "parentItem": pk,
                "note": "<p>Keep this note</p>"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("child note");
        create_item(
            &db,
            json!({
                "itemType": "attachment",
                "parentItem": pk,
                "linkMode": "imported_file",
                "contentType": "application/pdf",
                "title": "paper.pdf",
                "filename": "paper.pdf"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("child pdf");
        (pk, col.key)
    };

    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.metadata_http_hook = Some(Arc::new(MockUpdatesHttp));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));

    // Context menu exposes "Find Reference Updates…".
    cx.read(|cx| {
        let st = state.read(cx);
        let summary = st
            .items
            .iter()
            .find(|i| i.key == preprint_key)
            .expect("item in list");
        let menu = item_context_menu(st, summary);
        assert!(matches!(
            find_menu_action(&menu, "Find Reference Updates…"),
            Some(MenuAction::FindReferenceUpdates(keys)) if keys == &vec![preprint_key.clone()]
        ));
    });

    // Run off-UI-thread update lookup.
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            st.run_menu_action(MenuAction::FindReferenceUpdates(vec![preprint_key.clone()]), cx);
        });
    });

    // Wait for background executor to finish checking.
    for _ in 0..40 {
        cx.executor().advance_clock(Duration::from_millis(25));
        cx.run_until_parked();
        let done = cx.read(|cx| {
            state
                .read(cx)
                .reference_updates
                .as_ref()
                .is_some_and(|s| !s.active && s.completed == 1)
        });
        if done {
            break;
        }
    }

    cx.read(|cx| {
        let st = state.read(cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::ReferenceUpdates)));
        let sess = st.reference_updates.as_ref().expect("session");
        assert!(!sess.active);
        let entry = sess.current_entry().expect("entry");
        assert_eq!(entry.proposal.status, UpdateCheckStatus::PreprintUpgraded);
        assert!(entry.preprint_upgrade().is_some());
    });

    // Apply selected diffs.
    let applied = cx.update(|cx| state.update(cx, |st, cx| st.apply_reference_updates(None, cx)));
    assert!(applied);

    cx.read(|cx| {
        let st = state.read(cx);
        assert!(st.open_dialog.is_none());
        assert!(st.toasts.iter().any(|t| t.kind == ToastKind::Success));
    });

    let db = fixture.open_db().expect("reopen db");
    let detail = get_item_detail(&db, &preprint_key).unwrap().unwrap();
    assert_eq!(detail.data["itemType"], "journalArticle");
    assert_eq!(detail.data["DOI"], "10.1038/s41591-024-03001-x");
    assert_eq!(detail.data["publicationTitle"], "Nature Medicine");
    assert_eq!(detail.data["volume"], "30");
    assert_eq!(detail.data["pages"], "2100-2110");
    assert_eq!(detail.data["citationKey"], "genomics2023scale");
    let extra = detail.data["extra"].as_str().unwrap_or("");
    assert!(extra.contains("Preprint-DOI: 10.1101/2023.07.01.547100"));
    assert_eq!(detail.collections, vec![col_key]);
    assert!(detail.tags.iter().any(|t| t.tag == "genomics"));
    assert_eq!(detail.children.len(), 2);
}

#[gpui::test]
fn reference_updates_multi_item_batch_apply(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("ref-updates-batch").expect("empty fixture");
    let (k1, k2) = {
        let db = fixture.open_db().expect("open db");
        let i1 = create_item(
            &db,
            json!({
                "itemType": "preprint",
                "title": "Clinical Genomics at Scale",
                "DOI": "10.1101/2023.07.01.547100"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .unwrap();
        let i2 = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Second Cohort Study",
                "DOI": "10.1000/batch-two"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .unwrap();
        (
            i1.data["key"].as_str().unwrap().to_owned(),
            i2.data["key"].as_str().unwrap().to_owned(),
        )
    };

    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.metadata_http_hook = Some(Arc::new(MockUpdatesHttp));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));

    // Multi-select menu action carries both keys.
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            st.selected_keys = vec![k1.clone(), k2.clone()];
            st.primary_selected = Some(k1.clone());
            cx.notify();
        });
    });
    cx.read(|cx| {
        let st = state.read(cx);
        let summary = st.items.iter().find(|i| i.key == k1).unwrap();
        let menu = item_context_menu(st, summary);
        assert!(matches!(
            find_menu_action(&menu, "Find Reference Updates…"),
            Some(MenuAction::FindReferenceUpdates(keys)) if keys.len() == 2
        ));
    });

    cx.update(|cx| {
        state.update(cx, |st, cx| {
            st.find_reference_updates(vec![k1.clone(), k2.clone()], cx);
        });
    });

    for _ in 0..40 {
        cx.executor().advance_clock(Duration::from_millis(25));
        cx.run_until_parked();
        let done = cx.read(|cx| {
            state
                .read(cx)
                .reference_updates
                .as_ref()
                .is_some_and(|s| !s.active && s.completed == 2)
        });
        if done {
            break;
        }
    }

    let applied = cx.update(|cx| state.update(cx, |st, cx| st.apply_all_reference_updates(cx)));
    assert_eq!(applied, 2);

    let db = fixture.open_db().expect("reopen db");
    let d1 = get_item_detail(&db, &k1).unwrap().unwrap();
    let d2 = get_item_detail(&db, &k2).unwrap().unwrap();
    assert_eq!(d1.data["itemType"], "journalArticle");
    assert_eq!(d1.data["publicationTitle"], "Nature Medicine");
    assert_eq!(d2.data["publicationTitle"], "The Lancet");
    assert_eq!(d2.data["volume"], "403");
}
