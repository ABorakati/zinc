//! Headless UI and state integration tests for "Find Reference Updates & Preprint → Published Upgrade":
//!
//! * item context menu, item-pane "..." menu, and top-bar Tools menu expose "Find Reference Updates…";
//! * `OverlayHostView` modal renders live lookup progress, preprint-upgrade & field-level diffs,
//!   interactive field selection controls, up-to-date / not-found states, and clean cancellation;
//! * off-UI-thread `find_reference_updates` upgrades a preprint via mock HTTP (`metadata_http_hook`),
//!   preserving collections, tags, child notes, child PDF attachments, and citation keys when applying;
//! * multi-item batch navigation (`Next`, `Prev`, `Skip`), selective per-item apply, and
//!   `apply_all_reference_updates` update references cleanly and toast plain-language summaries.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::{Value, json};
use zn_base::error::CoreResult;
use zn_base::traits::{HttpBackend, HttpRequest, HttpResponse};
use zn_db::db::collections::{CreateCollectionOptions, create_collection};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_db::db::libraries::USER_LIBRARY;
use zn_ui_chrome::{OverlayHostView, TopBarView};
use zn_ui_itempane::ItemPaneView;
use zn_ui_list::item_context_menu;
use zn_ui_state::{
    ActiveDialog, AppState, MenuAction, PopupMenuItem, ReferenceUpdateChangeKind, ToastKind,
    UpdateCheckStatus,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};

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
        } else if req.url.contains("api.crossref.org/works/10.1101/2023.08.15.553200") {
            ok(json!({
                "message": {
                    "type": "posted-content",
                    "DOI": "10.1101/2023.08.15.553200",
                    "relation": {
                        "is-preprint-of": [{ "id-type": "doi", "id": "10.1038/s41591-024-03999-z" }]
                    }
                }
            }))
        } else if req.url.contains("api.crossref.org/works/10.1038/s41591-024-03999-z") {
            ok(json!({
                "message": {
                    "type": "journal-article",
                    "DOI": "10.1038/s41591-024-03999-z",
                    "title": ["Official Published Genomics Title"],
                    "container-title": ["Nature Medicine"],
                    "volume": "31",
                    "issue": "2",
                    "page": "410-422",
                    "ISSN": ["1078-8956"],
                    "abstract": "Whole-genome population study across clinical cohorts.",
                    "issued": { "date-parts": [[2024, 9, 15]] }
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
        } else if req.url.contains("api.crossref.org/works/10.1000/up-to-date") {
            ok(json!({
                "message": {
                    "type": "journal-article",
                    "DOI": "10.1000/up-to-date",
                    "title": ["Already Complete Study"],
                    "container-title": ["Nature"],
                    "volume": "620",
                    "issue": "7972",
                    "page": "10-20",
                    "issued": { "date-parts": [[2023, 8, 1]] }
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

fn find_menu_entry<'a>(items: &'a [PopupMenuItem], label: &str) -> Option<(&'a MenuAction, bool)> {
    items.iter().find_map(|item| match item {
        PopupMenuItem::Action {
            label: l,
            action,
            disabled,
            ..
        } if l == label => Some((action, *disabled)),
        _ => None,
    })
}

fn find_menu_action<'a>(items: &'a [PopupMenuItem], label: &str) -> Option<&'a MenuAction> {
    find_menu_entry(items, label).map(|(action, _)| action)
}

fn draw_overlay(vcx: &mut VisualTestContext, overlay: &Entity<OverlayHostView>) {
    let ov = overlay.clone();
    vcx.draw(
        point(px(0.), px(0.)),
        size(px(1100.), px(760.)),
        move |_, _| ov.into_element(),
    );
    vcx.run_until_parked();
}

fn wait_for_updates_done(
    vcx: &mut VisualTestContext,
    state: &Entity<AppState>,
    expected_completed: usize,
) {
    for _ in 0..60 {
        vcx.executor().advance_clock(Duration::from_millis(25));
        vcx.run_until_parked();
        let done = vcx.read(|cx| {
            state
                .read(cx)
                .reference_updates
                .as_ref()
                .is_some_and(|s| !s.active && s.completed == expected_completed)
        });
        if done {
            return;
        }
    }
    panic!("reference updates lookup did not finish (expected {expected_completed} completed)");
}

fn open_top_bar_tools_menu(
    vcx: &mut VisualTestContext,
    top_bar: &Entity<TopBarView>,
    state: &Entity<AppState>,
) -> Vec<PopupMenuItem> {
    state.update(vcx, |st, cx| st.close_menu(cx));
    vcx.simulate_resize(size(px(1100.), px(120.)));
    vcx.run_until_parked();
    for _ in 0..2 {
        let tb = top_bar.clone();
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(1100.), px(120.)),
            move |_, _| tb.into_element(),
        );
        vcx.run_until_parked();
    }
    for x in (16..=400).step_by(8) {
        vcx.simulate_mouse_down(
            point(px(x as f32), px(14.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        vcx.run_until_parked();
        let found = vcx.read(|cx| {
            state
                .read(cx)
                .open_menu
                .as_ref()
                .filter(|m| find_menu_action(&m.items, "Find Duplicates…").is_some())
                .map(|m| m.items.clone())
        });
        if let Some(items) = found {
            return items;
        }
    }
    panic!("could not locate Tools menu in TopBarView menubar");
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

#[gpui::test]
fn overlay_modal_renders_and_handles_field_selection_and_cancel(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("ref-updates-overlay-select").expect("empty fixture");
    let preprint_key = {
        let db = fixture.open_db().expect("open db");
        let created = create_item(
            &db,
            json!({
                "itemType": "preprint",
                "title": "My Custom Preprint Title",
                "DOI": "10.1101/2023.08.15.553200",
                "url": "https://www.biorxiv.org/content/10.1101/2023.08.15.553200v1",
                "date": "2023-08-15"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("create preprint");
        created.data["key"].as_str().unwrap().to_owned()
    };

    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.metadata_http_hook = Some(Arc::new(MockUpdatesHttp));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_overlay = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st_for_overlay, cx));

    draw_overlay(vcx, &overlay);

    // Trigger lookup through MenuAction and render a frame while lookup is active.
    state.update(vcx, |st, cx| {
        st.run_menu_action(
            MenuAction::FindReferenceUpdates(vec![preprint_key.clone()]),
            cx,
        );
    });
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::ReferenceUpdates)));
        assert!(st.reference_updates.as_ref().is_some_and(|s| s.active));
    });
    {
        let ov = overlay.clone();
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(1100.), px(760.)),
            move |_, _| ov.into_element(),
        );
    }

    // Finish background lookup and render the completed diff modal.
    wait_for_updates_done(vcx, &state, 1);
    draw_overlay(vcx, &overlay);

    let (total_diffs, default_selected) = vcx.read(|cx| {
        let st = state.read(cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::ReferenceUpdates)));
        let sess = st.reference_updates.as_ref().expect("active session");
        assert!(!sess.active);
        let entry = sess.current_entry().expect("current entry");
        assert_eq!(entry.proposal.status, UpdateCheckStatus::PreprintUpgraded);
        assert!(entry.preprint_upgrade().is_some());

        let has_upgrade = entry
            .diffs()
            .iter()
            .any(|d| d.change_kind == ReferenceUpdateChangeKind::PreprintUpgrade);
        let has_added = entry
            .diffs()
            .iter()
            .any(|d| d.field == "abstractNote" && d.change_kind == ReferenceUpdateChangeKind::Added);
        let has_updated_title = entry
            .diffs()
            .iter()
            .any(|d| d.field == "title" && d.change_kind == ReferenceUpdateChangeKind::Updated);
        assert!(has_upgrade, "expected PreprintUpgrade diffs");
        assert!(has_added, "expected Added diff for missing abstractNote");
        assert!(
            has_updated_title,
            "expected Updated diff for user-edited title"
        );

        // Preprint upgrade & missing fields are selected by default; user-edited title is not.
        assert!(entry.is_field_selected("itemType"));
        assert!(entry.is_field_selected("DOI"));
        assert!(entry.is_field_selected("publicationTitle"));
        assert!(entry.is_field_selected("abstractNote"));
        assert!(!entry.is_field_selected("title"));

        let total = entry.diffs().len();
        let selected = entry.selected_count();
        assert_eq!(selected, total - 1);
        (total, selected)
    });

    // Toggle user-edited title on, then back off, re-rendering OverlayHostView each time.
    state.update(vcx, |st, cx| st.toggle_reference_update_field("title", cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let entry = state
            .read(cx)
            .reference_updates
            .as_ref()
            .unwrap()
            .current_entry()
            .unwrap();
        assert!(entry.is_field_selected("title"));
        assert_eq!(entry.selected_count(), total_diffs);
    });

    state.update(vcx, |st, cx| st.toggle_reference_update_field("title", cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let entry = state
            .read(cx)
            .reference_updates
            .as_ref()
            .unwrap()
            .current_entry()
            .unwrap();
        assert!(!entry.is_field_selected("title"));
        assert_eq!(entry.selected_count(), default_selected);
    });

    // Deselect all -> Select all -> Fill missing only, re-rendering after every transition.
    state.update(vcx, |st, cx| st.deselect_all_reference_update_fields(cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let entry = state
            .read(cx)
            .reference_updates
            .as_ref()
            .unwrap()
            .current_entry()
            .unwrap();
        assert_eq!(entry.selected_count(), 0);
        assert!(!entry.is_field_selected("DOI"));
        assert!(!entry.is_field_selected("abstractNote"));
    });

    state.update(vcx, |st, cx| st.select_all_reference_update_fields(cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let entry = state
            .read(cx)
            .reference_updates
            .as_ref()
            .unwrap()
            .current_entry()
            .unwrap();
        assert_eq!(entry.selected_count(), total_diffs);
        assert!(entry.is_field_selected("title"));
        assert!(entry.is_field_selected("abstractNote"));
        assert!(entry.is_field_selected("DOI"));
    });

    state.update(vcx, |st, cx| {
        st.select_missing_only_reference_update_fields(cx);
    });
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let entry = state
            .read(cx)
            .reference_updates
            .as_ref()
            .unwrap()
            .current_entry()
            .unwrap();
        assert_eq!(entry.selected_count(), default_selected);
        assert!(!entry.is_field_selected("title"));
        assert!(entry.is_field_selected("abstractNote"));
        assert!(entry.is_field_selected("itemType"));
        assert!(entry.is_field_selected("DOI"));
    });

    // Click OverlayHostView dimmed backdrop outside the centered card -> closes dialog cleanly.
    vcx.simulate_mouse_down(
        point(px(4.), px(4.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    vcx.run_until_parked();
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(st.open_dialog.is_none());
        assert!(st.reference_updates.is_none());
    });

    // Re-open and close explicitly via `close_reference_updates` -> still clean and non-mutating.
    state.update(vcx, |st, cx| {
        st.find_reference_updates(vec![preprint_key.clone()], cx);
    });
    wait_for_updates_done(vcx, &state, 1);
    draw_overlay(vcx, &overlay);
    state.update(vcx, |st, cx| st.close_reference_updates(cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(st.open_dialog.is_none());
        assert!(st.reference_updates.is_none());
    });

    // Verify cancelling did not mutate the database item.
    let db = fixture.open_db().expect("reopen db");
    let detail = get_item_detail(&db, &preprint_key).unwrap().unwrap();
    assert_eq!(detail.data["itemType"], "preprint");
    assert_eq!(detail.data["title"], "My Custom Preprint Title");
    assert_eq!(detail.data["DOI"], "10.1101/2023.08.15.553200");
    assert!(
        detail
            .data
            .get("publicationTitle")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    );
}

#[gpui::test]
fn overlay_modal_renders_up_to_date_and_not_found_states(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("ref-updates-empty-states").expect("empty fixture");
    let (up_to_date_key, not_found_key) = {
        let db = fixture.open_db().expect("open db");
        let up_to_date = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Already Complete Study",
                "DOI": "10.1000/up-to-date",
                "publicationTitle": "Nature",
                "volume": "620",
                "issue": "7972",
                "pages": "10-20",
                "date": "2023-08-01",
                "url": "https://doi.org/10.1000/up-to-date"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("create up-to-date item");
        let not_found = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Unindexed Manuscript Without Record",
                "DOI": "10.1000/does-not-exist"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("create not-found item");
        (
            up_to_date.data["key"].as_str().unwrap().to_owned(),
            not_found.data["key"].as_str().unwrap().to_owned(),
        )
    };

    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.metadata_http_hook = Some(Arc::new(MockUpdatesHttp));
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_overlay = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st_for_overlay, cx));

    // 1. UpToDate modal state renders cleanly with zero diffs.
    state.update(vcx, |st, cx| {
        st.run_menu_action(
            MenuAction::FindReferenceUpdates(vec![up_to_date_key.clone()]),
            cx,
        );
    });
    wait_for_updates_done(vcx, &state, 1);
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::ReferenceUpdates)));
        let entry = st
            .reference_updates
            .as_ref()
            .expect("session")
            .current_entry()
            .expect("entry");
        assert_eq!(entry.proposal.status, UpdateCheckStatus::UpToDate);
        assert!(entry.diffs().is_empty());
        assert!(!entry.has_changes());
        assert_eq!(entry.selected_count(), 0);
    });
    state.update(vcx, |st, cx| st.close_reference_updates(cx));
    draw_overlay(vcx, &overlay);

    // 2. NotFound modal state renders cleanly with zero diffs.
    state.update(vcx, |st, cx| {
        st.run_menu_action(
            MenuAction::FindReferenceUpdates(vec![not_found_key.clone()]),
            cx,
        );
    });
    wait_for_updates_done(vcx, &state, 1);
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::ReferenceUpdates)));
        let entry = st
            .reference_updates
            .as_ref()
            .expect("session")
            .current_entry()
            .expect("entry");
        assert_eq!(entry.proposal.status, UpdateCheckStatus::NotFound);
        assert!(entry.diffs().is_empty());
        assert!(!entry.has_changes());
        assert_eq!(entry.selected_count(), 0);
    });
    state.update(vcx, |st, cx| st.close_reference_updates(cx));
    draw_overlay(vcx, &overlay);
}

#[gpui::test]
fn batch_modal_navigation_skip_and_selective_apply(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("ref-updates-batch-nav").expect("empty fixture");
    let (k1, k2) = {
        let db = fixture.open_db().expect("open db");
        let i1 = create_item(
            &db,
            json!({
                "itemType": "preprint",
                "title": "My Custom Preprint Title",
                "DOI": "10.1101/2023.08.15.553200",
                "url": "https://www.biorxiv.org/content/10.1101/2023.08.15.553200v1",
                "date": "2023-08-15"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("create preprint");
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
        .expect("create article");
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
    let st_for_overlay = state.clone();
    let (overlay, vcx) = cx.add_window_view(move |_, cx| OverlayHostView::new(st_for_overlay, cx));

    // Session 1: verify Prev / Next navigation and Skip advancing item 1 -> item 2 -> close.
    state.update(vcx, |st, cx| {
        st.run_menu_action(
            MenuAction::FindReferenceUpdates(vec![k1.clone(), k2.clone()]),
            cx,
        );
    });
    wait_for_updates_done(vcx, &state, 2);
    draw_overlay(vcx, &overlay);

    vcx.read(|cx| {
        let sess = state.read(cx).reference_updates.as_ref().expect("session");
        assert_eq!(sess.total, 2);
        assert_eq!(sess.cursor, 0);
        assert!(!sess.has_prev());
        assert!(sess.has_next());
        assert_eq!(sess.pending_count(), 2);
        assert_eq!(sess.current_entry().unwrap().item_key, k1);
    });

    // Next -> index 1; Next again stays clamped at index 1.
    state.update(vcx, |st, cx| st.next_reference_update_item(cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let sess = state.read(cx).reference_updates.as_ref().expect("session");
        assert_eq!(sess.cursor, 1);
        assert!(sess.has_prev());
        assert!(!sess.has_next());
        assert_eq!(sess.current_entry().unwrap().item_key, k2);
    });
    state.update(vcx, |st, cx| st.next_reference_update_item(cx));
    assert_eq!(
        vcx.read(|cx| state.read(cx).reference_updates.as_ref().unwrap().cursor),
        1
    );

    // Prev -> index 0; Prev again stays clamped at index 0.
    state.update(vcx, |st, cx| st.prev_reference_update_item(cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let sess = state.read(cx).reference_updates.as_ref().expect("session");
        assert_eq!(sess.cursor, 0);
        assert!(!sess.has_prev());
        assert!(sess.has_next());
        assert_eq!(sess.current_entry().unwrap().item_key, k1);
    });
    state.update(vcx, |st, cx| st.prev_reference_update_item(cx));
    assert_eq!(
        vcx.read(|cx| state.read(cx).reference_updates.as_ref().unwrap().cursor),
        0
    );

    // Skip item 1 -> marks skipped and advances cursor to item 2.
    state.update(vcx, |st, cx| st.skip_current_reference_update(cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::ReferenceUpdates)));
        let sess = st.reference_updates.as_ref().expect("session");
        assert_eq!(sess.cursor, 1);
        assert!(sess.entries[0].skipped);
        assert!(!sess.entries[0].applied);
        assert_eq!(sess.pending_count(), 1);
    });

    // Skip item 2 -> no remaining pending items, closes modal cleanly without DB edits.
    state.update(vcx, |st, cx| st.skip_current_reference_update(cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(st.open_dialog.is_none());
        assert!(st.reference_updates.is_none());
    });

    // Session 2: selectively apply item 1 (omitting deselected `abstractNote` and user-edited `title`),
    // verify cursor advances cleanly to item 2, then skip item 2 to finish.
    state.update(vcx, |st, cx| {
        st.find_reference_updates(vec![k1.clone(), k2.clone()], cx);
    });
    wait_for_updates_done(vcx, &state, 2);
    draw_overlay(vcx, &overlay);

    state.update(vcx, |st, cx| {
        st.toggle_reference_update_field("abstractNote", cx);
    });
    draw_overlay(vcx, &overlay);

    let applied = state.update(vcx, |st, cx| st.apply_reference_updates(None, cx));
    assert!(applied);
    draw_overlay(vcx, &overlay);

    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(matches!(st.open_dialog, Some(ActiveDialog::ReferenceUpdates)));
        let sess = st.reference_updates.as_ref().expect("session");
        assert_eq!(sess.cursor, 1, "applying item 1 advances cursor to item 2");
        assert_eq!(sess.current_entry().unwrap().item_key, k2);
        assert!(sess.entries[0].applied);
        assert_eq!(sess.applied_count, 1);
        assert_eq!(sess.upgraded_count, 1);
        assert_eq!(sess.pending_count(), 1);
    });

    // Navigate back to render the "Updates applied to this reference." banner cleanly, then return to item 2.
    state.update(vcx, |st, cx| st.prev_reference_update_item(cx));
    draw_overlay(vcx, &overlay);
    state.update(vcx, |st, cx| st.next_reference_update_item(cx));
    draw_overlay(vcx, &overlay);

    // Skip item 2 -> finishes batch session and displays summary toast.
    state.update(vcx, |st, cx| st.skip_current_reference_update(cx));
    draw_overlay(vcx, &overlay);
    vcx.read(|cx| {
        let st = state.read(cx);
        assert!(st.open_dialog.is_none());
        assert!(st.reference_updates.is_none());
        let toast = st.toasts.last().expect("summary toast shown");
        assert_eq!(toast.kind, ToastKind::Success);
        assert_eq!(toast.title, "Updated 1 reference");
    });

    // Verify selective DB mutations: item 1 upgraded without overwriting title or adding deselected abstract;
    // item 2 skipped and unchanged.
    let db = fixture.open_db().expect("reopen db");
    let d1 = get_item_detail(&db, &k1).unwrap().unwrap();
    let d2 = get_item_detail(&db, &k2).unwrap().unwrap();
    assert_eq!(d1.data["itemType"], "journalArticle");
    assert_eq!(d1.data["DOI"], "10.1038/s41591-024-03999-z");
    assert_eq!(d1.data["publicationTitle"], "Nature Medicine");
    assert_eq!(d1.data["title"], "My Custom Preprint Title");
    assert!(
        d1.data
            .get("abstractNote")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty),
        "deselected abstractNote must not be written"
    );
    assert!(
        d2.data
            .get("publicationTitle")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty),
        "skipped item 2 must remain unchanged"
    );
}

#[gpui::test]
fn item_pane_more_menu_exposes_find_reference_updates(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("ref-updates-item-pane-menu").expect("empty fixture");
    let item_key = {
        let db = fixture.open_db().expect("open db");
        let created = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Regular Item For Inspector Menu",
                "DOI": "10.1000/batch-two"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("create item");
        created.data["key"].as_str().unwrap().to_owned()
    };

    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_pane = state.clone();
    let (pane, vcx) = cx.add_window_view(move |_, cx| ItemPaneView::new(st_for_pane, cx));

    state.update(vcx, |s, cx| {
        let idx = s
            .items
            .iter()
            .position(|it| it.key == item_key)
            .unwrap_or(0);
        s.select_item(item_key.clone(), idx, false, false, cx);
        s.close_menu(cx);
    });
    for _ in 0..2 {
        let p = pane.clone();
        vcx.draw(
            point(px(0.), px(0.)),
            size(px(420.), px(700.)),
            move |_, _| p.into_element(),
        );
        vcx.run_until_parked();
    }
    let bounds = vcx.read(|cx| pane.read(cx).test_action_row_bounds());
    let last = bounds.last().expect("action row bounds measured");
    let more_center = point(last.right() - px(15.), last.center().y);
    vcx.simulate_mouse_down(more_center, MouseButton::Left, Modifiers::default());
    vcx.run_until_parked();

    vcx.read(|cx| {
        let menu = state
            .read(cx)
            .open_menu
            .as_ref()
            .expect("item pane more menu opened");
        assert!(
            matches!(
                find_menu_entry(&menu.items, "Find Reference Updates…"),
                Some((MenuAction::FindReferenceUpdates(keys), false)) if keys == &vec![item_key.clone()]
            ),
            "item pane ... menu must expose enabled Find Reference Updates… for regular item"
        );
    });
}

#[gpui::test]
fn top_bar_tools_menu_exposes_find_reference_updates_by_selection(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("ref-updates-topbar-tools").expect("empty fixture");
    let (k1, k2) = {
        let db = fixture.open_db().expect("open db");
        let i1 = create_item(
            &db,
            json!({
                "itemType": "preprint",
                "title": "First Reference",
                "DOI": "10.1101/2023.07.01.547100"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("item 1");
        let i2 = create_item(
            &db,
            json!({
                "itemType": "journalArticle",
                "title": "Second Reference",
                "DOI": "10.1000/batch-two"
            })
            .as_object()
            .unwrap(),
            Some(USER_LIBRARY),
            CreateItemOptions::default(),
        )
        .expect("item 2");
        (
            i1.data["key"].as_str().unwrap().to_owned(),
            i2.data["key"].as_str().unwrap().to_owned(),
        )
    };

    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app_state.show_menubar = true;
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st_for_topbar = state.clone();
    let (top_bar, vcx) = cx.add_window_view(move |_, cx| TopBarView::new(st_for_topbar, cx));

    // 1. Empty selection: Tools menu lists "Find Reference Updates…" disabled with empty keys.
    state.update(vcx, |st, cx| {
        st.selected_keys.clear();
        st.primary_selected = None;
        cx.notify();
    });
    let empty_tools = open_top_bar_tools_menu(vcx, &top_bar, &state);
    assert!(
        matches!(
            find_menu_entry(&empty_tools, "Find Reference Updates…"),
            Some((MenuAction::FindReferenceUpdates(keys), true)) if keys.is_empty()
        ),
        "Tools menu Find Reference Updates… must be disabled when selected_keys is empty"
    );

    // 2. Single item selected: enabled and carries that key.
    state.update(vcx, |st, cx| {
        let idx = st.items.iter().position(|it| it.key == k1).unwrap_or(0);
        st.select_item(k1.clone(), idx, false, false, cx);
    });
    let single_tools = open_top_bar_tools_menu(vcx, &top_bar, &state);
    assert!(
        matches!(
            find_menu_entry(&single_tools, "Find Reference Updates…"),
            Some((MenuAction::FindReferenceUpdates(keys), false)) if keys == &vec![k1.clone()]
        ),
        "Tools menu Find Reference Updates… must be enabled with selected key"
    );

    // 3. Multiple items selected: enabled and carries all selected keys.
    state.update(vcx, |st, cx| {
        st.selected_keys = vec![k1.clone(), k2.clone()];
        st.primary_selected = Some(k1.clone());
        cx.notify();
    });
    let multi_tools = open_top_bar_tools_menu(vcx, &top_bar, &state);
    assert!(
        matches!(
            find_menu_entry(&multi_tools, "Find Reference Updates…"),
            Some((MenuAction::FindReferenceUpdates(keys), false)) if keys == &vec![k1.clone(), k2.clone()]
        ),
        "Tools menu Find Reference Updates… must carry all multi-selected keys"
    );
}
