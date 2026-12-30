//! What a screen reader gets from the item list: a row per drawn paper with its title, creators,
//! year and selected state, a click that does what a mouse click does, and the status bar's count.

use gpui::{
    AccessibleAction, AppContext as _, Entity, TestAppContext, VisualTestContext, px, size,
};
use serde_json::Value;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_state::{AppState, GroupBy, ViewMode};

use zn_gpui_app::ZincApp;

struct Node {
    id: u64,
    role: String,
    /// The label, or the value of a text.
    name: String,
    selected: Option<bool>,
    clickable: bool,
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn tree(cx: &mut VisualTestContext) -> Vec<Node> {
    redraw(cx);
    let json = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("the tree is recorded");
    let tree: Value = serde_json::from_str(&json).expect("json");
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    tree["nodes"]
        .as_object()
        .expect("nodes")
        .values()
        .map(|node| {
            let aria = &node["aria"];
            let label = text(&aria["label"]);
            Node {
                id: text(&node["accesskit_id"]).parse().expect("id"),
                role: text(&aria["role"]),
                name: if label.is_empty() {
                    text(&aria["value"])
                } else {
                    label
                },
                selected: aria["selected"].as_bool(),
                clickable: aria["on_action"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|a| a == "Click")),
            }
        })
        .collect()
}

/// The rows that are papers (none is expanded here): headings and the like have no selected state.
fn papers(cx: &mut VisualTestContext, role: &str) -> Vec<Node> {
    tree(cx)
        .into_iter()
        .filter(|n| n.role == role && n.selected.is_some())
        .collect()
}

fn selected(cx: &mut VisualTestContext, state: &Entity<AppState>) -> Vec<String> {
    cx.read(|cx| state.read(cx).selected_keys.clone())
}

#[gpui::test]
fn screen_readers_read_and_click_the_rows_of_both_views(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("list-a11y").expect("fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let mut app =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    app.suppress_startup_connector_prompt();
    cx.update(|cx| cx.set_global(app.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app));
    let st = state.clone();
    let (_, cx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    cx.simulate_resize(size(px(1400.), px(2000.)));
    cx.simulate_accessibility_activation();

    for (mode, role) in [(ViewMode::Cards, "ListItem"), (ViewMode::Table, "Row")] {
        state.update(cx, |st, cx| {
            st.view_mode = mode;
            st.set_group_by(GroupBy::None, cx);
            st.clear_selection(cx);
            cx.notify();
        });
        cx.simulate_resize(size(px(1400.), px(2000.)));
        redraw(cx);
        let total = cx.read(|cx| state.read(cx).items.len());

        let rows = papers(cx, role);
        assert_eq!(rows.len(), total, "{role}: every paper fits the window");
        let gray = rows
            .iter()
            .find(|n| n.name.starts_with("Historical Treatise"))
            .expect("row by title");
        assert!(
            gray.name.contains("Gray") && gray.name.ends_with(", 1890"),
            "title, creators, year: {}",
            gray.name
        );
        assert!(rows.iter().all(|n| n.clickable && n.selected == Some(false)));
        let count = format!("{total} items");
        assert!(
            tree(cx).iter().any(|n| n.role == "Label" && n.name == count),
            "the status bar's count is text"
        );

        cx.simulate_accessibility_action(gray.id, AccessibleAction::Click);
        assert_eq!(selected(cx, &state), [seed_keys::ITEM_FUZZY_CIRCA], "{role}");
        let rows = papers(cx, role);
        let chosen: Vec<&str> = rows
            .iter()
            .filter(|n| n.selected == Some(true))
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(chosen.len(), 1, "{role}: {chosen:?}");
        assert!(chosen[0].starts_with("Historical Treatise"));
        let count = format!("{count} · 1 selected");
        assert!(tree(cx).iter().any(|n| n.role == "Label" && n.name == count));

        // Make the window shorter until only a sliver of the second paper is left: rows that are
        // not drawn are not in the tree, and the cut-off row can still be clicked.
        state.update(cx, |st, cx| st.clear_selection(cx));
        redraw(cx);
        let second = if mode == ViewMode::Cards {
            "card-surface-1"
        } else {
            "table-row-1"
        };
        let row = cx.debug_bounds(second).expect("second row");
        let (key, title) = cx.read(|cx| {
            let item = &state.read(cx).items[1];
            (item.key.clone(), item.title.clone())
        });
        let mut height = row.bottom() + px(60.);
        let (mut cut, mut drawn) = (None, 0);
        loop {
            cx.simulate_resize(size(px(1400.), height));
            let rows = papers(cx, role);
            let Some(second) = rows.iter().find(|n| n.name.starts_with(&title)) else {
                break;
            };
            (cut, drawn) = (Some((height, second.id)), rows.len());
            height -= px(2.);
        }
        let (height, id) = cut.expect("the second row was drawn");
        assert!(drawn < total, "{role}: {drawn} of {total} rows");
        cx.simulate_resize(size(px(1400.), height));
        redraw(cx);
        cx.simulate_accessibility_action(id, AccessibleAction::Click);
        assert_eq!(selected(cx, &state), [key], "{role}: a cut-off row");
        cx.simulate_resize(size(px(1400.), px(2000.)));
    }
}
