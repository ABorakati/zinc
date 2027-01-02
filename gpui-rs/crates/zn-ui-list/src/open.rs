//! Opening an item or its file. From a New Tab page, what opens takes the place of the page.

use gpui::Context;
use zn_ui_state::attachment_kind::primary_attachment;
use zn_ui_state::{AppState, ChildSummary};

/// The file to open for a result: the main one of the item, or the item itself when it is a file.
pub(crate) fn file_of(st: &AppState, key: &str) -> Option<String> {
    st.main_file_of(key).or_else(|| {
        if st.items.iter().any(|item| item.key == key && item.item_type == "attachment") {
            return Some(key.to_owned());
        }
        let children = st.children_of(key);
        let file = primary_attachment(&children).or_else(|| children.iter().find(|c| c.item_type == "attachment"));
        file.map(|file| file.key.clone())
    })
}

pub(crate) fn open_file(
    st: &mut AppState,
    file: &str,
    title: &str,
    item_key: &str,
    new_tab: Option<&str>,
    cx: &mut Context<AppState>,
) {
    match new_tab {
        Some(tab) => st.open_attachment_replacing_new_tab(file, title, item_key, tab, cx),
        None => st.open_attachment(file, title, item_key, cx),
    }
}

/// Opens an item in the place of the New Tab page `tab`: the note, the file or the first note of it, else the item in
/// the library.
pub(crate) fn open_item_in_place(st: &mut AppState, key: &str, tab: &str, cx: &mut Context<AppState>) {
    let Some(index) = st.items.iter().position(|item| item.key == key) else {
        return;
    };
    let item = st.items[index].clone();
    let title = if item.title.trim().is_empty() { "(untitled)" } else { item.title.as_str() };
    if item.item_type == "note" {
        st.open_note_tab(key, title, None, Some(tab), cx);
        return;
    }
    let own_file = || (item.item_type == "attachment").then(|| key.to_owned());
    if let Some(file) = st.main_file_to_open(&item).or_else(own_file) {
        st.open_attachment_replacing_new_tab(&file, title, key, tab, cx);
        return;
    }
    if item.note_count > 0 && open_note_of(st, key, tab, cx) {
        return;
    }
    st.select_item(key.to_owned(), index, false, false, cx);
    st.close_new_tab(tab, cx);
}

/// Opens the first note of an item in the place of the New Tab page `tab`.
pub(crate) fn open_note_of(st: &mut AppState, parent: &str, tab: &str, cx: &mut Context<AppState>) -> bool {
    let Some(note) = st.children_of(parent).into_iter().find(|child| child.item_type == "note") else {
        return false;
    };
    st.open_note_tab(&note.key, &note.title, Some(parent.to_owned()), Some(tab), cx);
    true
}

/// Opens an attachment or a note below an item. In the library, a note opens in the item pane instead.
pub(crate) fn open_child(
    st: &mut AppState,
    parent: &str,
    title: &str,
    child: &ChildSummary,
    new_tab: Option<&str>,
    cx: &mut Context<AppState>,
) {
    match new_tab {
        Some(tab) if child.item_type == "note" => {
            st.open_note_tab(&child.key, title, Some(parent.to_owned()), Some(tab), cx);
        }
        Some(tab) if child.link_mode.as_deref() != Some("linked_url") => {
            st.open_attachment_replacing_new_tab(&child.key, title, parent, tab, cx);
        }
        _ => st.open_child(parent, title, child, cx),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use gpui::{AppContext as _, TestAppContext};
    use zn_ui_state::{ActiveTab, AppState, ChildSummary, HybridSearchHit, QuickSearchMode, SearchHit};

    use crate::results::open_hit;

    /// The library lists none of the items here, so the main file comes from the files that are already read.
    #[gpui::test]
    fn a_hit_opens_the_main_file_and_not_the_oldest_one(cx: &mut TestAppContext) {
        let file = |key: &str, content_type: &str| ChildSummary {
            key: key.to_owned(),
            item_type: "attachment".to_owned(),
            title: key.to_owned(),
            content_type: Some(content_type.to_owned()),
            link_mode: Some("imported_file".to_owned()),
            has_file: true,
            annotation_count: 0,
            agent_file: false,
        };
        for (mode, new_tab) in [
            (QuickSearchMode::Semantic, None),
            (QuickSearchMode::Semantic, Some("tab")),
            (QuickSearchMode::Fulltext, None),
            (QuickSearchMode::Fulltext, Some("tab")),
        ] {
            let mut app = AppState::open(None, true).expect("demo state");
            app.items = Default::default();
            app.qmode = mode;
            app.filter_query = "article".to_owned();
            app.fulltext_hits = vec![SearchHit {
                key: "ARTICLE1".to_owned(),
                title: "An article".to_owned(),
                creators_summary: String::new(),
                year: None,
                snippet: String::new(),
                matched_in: Vec::new(),
                rank: 0.0,
                matched_attachment_key: None,
                matched_page: None,
            }];
            app.hybrid_search_hits = vec![HybridSearchHit {
                key: "ARTICLE1".to_owned(),
                title: "An article".to_owned(),
                creators_summary: String::new(),
                year: None,
                snippet: String::new(),
                matched_in: Vec::new(),
                matched_attachment_key: None,
                matched_page: None,
                lexical_rank: None,
                semantic_score: None,
                relevance: 0.0,
                hybrid_score: 0.0,
            }];
            app.item_children.insert(
                "ARTICLE1".to_owned(),
                vec![file("WEBPAGE1", "text/html"), file("MAINPDF1", "application/pdf")],
            );
            let state = cx.new(|_| app);
            state.update(cx, |st, cx| {
                open_hit(st, "ARTICLE1", new_tab, cx);
                assert_eq!(st.active_tab, ActiveTab::Reader("MAINPDF1".to_owned()), "{mode:?} {new_tab:?}");
            });
        }
    }
}
