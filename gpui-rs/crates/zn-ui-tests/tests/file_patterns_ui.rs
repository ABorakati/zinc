//! Settings > Files: the patterns for file names and subfolders, with examples from the library.

use gpui::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_settings::SettingsView;
use zn_ui_state::{AppState, DEFAULT_FILE_NAME, StoragePatch};

const FILE_NAME: &str = "text-input File name";
const PAPERS: &str = "text-input Subfolder for papers";
const AI_NOTES: &str = "text-input Subfolder for AI notes";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    state: Entity<AppState>,
    _env: EnvIsolationGuard,
}

fn add_paper(fixture: &TempLibraryFixture, key: &str, author: &str, year: i64, title: &str) {
    let data = serde_json::json!({
        "key": key,
        "itemType": "journalArticle",
        "title": title,
        "creators": [{"creatorType": "author", "firstName": "Ada", "lastName": author}],
        "date": year.to_string(),
    });
    let db = fixture.open_db().unwrap();
    db.execute(
        "INSERT INTO items(key, item_type, title, creators_summary, year, data, date_added, date_modified)
         VALUES(?, 'journalArticle', ?, ?, ?, ?, ?, '2024-03-09T00:00:00Z')",
        &[
            SqlValue::Text(key.to_owned()),
            SqlValue::Text(title.to_owned()),
            SqlValue::Text(author.to_owned()),
            SqlValue::Integer(year),
            SqlValue::Text(data.to_string()),
            SqlValue::Text(format!("{year}-01-01T00:00:00Z")),
        ],
    )
    .unwrap();
}

fn open<'a>(cx: &'a mut TestAppContext, fixture: &TempLibraryFixture) -> Rig<'a> {
    open_in(cx, fixture, SettingsView::new).0
}

/// The settings in the view that `make` makes.
fn open_in<'a, V: gpui::Render>(
    cx: &'a mut TestAppContext,
    fixture: &TempLibraryFixture,
    make: fn(Entity<AppState>, &mut gpui::Context<V>) -> V,
) -> (Rig<'a>, Entity<V>) {
    let env = EnvIsolationGuard::enter(Some(fixture));
    let mut app = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).unwrap();
    app.suppress_startup_connector_prompt();
    cx.update(|cx| {
        zn_ui_theme::bind_text_input_keys(cx);
        cx.set_global(app.build_theme_tokens());
    });
    let state = cx.new(|_| app);
    state.update(cx, |s, cx| {
        s.open_settings(Some("files"), cx);
        s.settings_query = "file name patterns".to_owned();
    });
    let shown = state.clone();
    let (view, cx) = cx.add_window_view(move |_, cx| make(shown, cx));
    // Only the active window tells a field that it lost the focus.
    cx.update(|window, _| window.activate_window());
    cx.simulate_resize(size(px(1280.), px(900.)));
    cx.run_until_parked();
    (Rig { cx, state, _env: env }, view)
}

impl Rig<'_> {
    fn click(&mut self, name: &'static str) {
        let place = self.cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not shown"));
        self.cx.simulate_click(place.center(), Modifiers::default());
        self.cx.run_until_parked();
    }

    /// Replace what is in a field, without Enter.
    fn type_in(&mut self, field: &'static str, text: &str) {
        self.click(field);
        self.cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" });
        self.cx.simulate_keystrokes("backspace");
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn shows(&mut self, result: &'static str) -> bool {
        self.cx.debug_bounds(result).is_some()
    }

    fn saved(&mut self) -> [String; 3] {
        let view = self.cx.read(|cx| self.state.read(cx).attachment_storage());
        [view.file_pattern, view.subfolder, view.agent_folder]
    }
}

#[gpui::test]
fn each_pattern_shows_what_it_gives_for_a_paper(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns").unwrap();
    add_paper(&fixture, "OLDER001", "Miller", 2019, "Loud rooms");
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);

    // Nothing is set: the default name of the newest paper.
    assert!(rig.shows("pattern-result Smith - 2020 - Quiet rooms.pdf"));
    assert!(rig.shows("pattern-result No subfolder"));
    assert!(rig.shows("pattern-result AGENTS Smith 2020 Quiet rooms/AGENTS.md"));

    // The results follow the typing. The AI notes are not put into the subfolder for papers. Nothing is saved yet.
    rig.type_in(PAPERS, "{%a}/{%y}");
    assert!(rig.shows("pattern-result Smith/2020/"));
    assert!(rig.shows("pattern-result AGENTS Smith 2020 Quiet rooms/AGENTS.md"));
    assert_eq!(rig.saved()[1], "");

    // Leaving the field saves it.
    rig.type_in(FILE_NAME, "{%y} {%t}");
    assert!(rig.shows("pattern-result 2020 Quiet rooms.pdf"));
    assert_eq!(rig.saved()[1], "{%a}/{%y}");
    assert_eq!(rig.saved()[0], DEFAULT_FILE_NAME);
    rig.cx.simulate_keystrokes("enter");
    assert_eq!(rig.saved()[0], "{%y} {%t}");

    // Another paper of the library.
    rig.click("settings-example-paper");
    rig.cx.simulate_input("loud");
    rig.cx.run_until_parked();
    rig.click("settings-found-paper-0");
    assert!(rig.shows("pattern-result 2019 Loud rooms.pdf"));
    assert!(rig.shows("pattern-result Miller/2019/"));

    // Going to another page of the settings leaves the field too.
    rig.type_in(PAPERS, "{%y}");
    rig.state.update(rig.cx, |s, cx| {
        s.settings_query.clear();
        s.open_settings(Some("general"), cx);
    });
    rig.cx.run_until_parked();
    assert!(!rig.shows(PAPERS));
    assert_eq!(rig.saved()[1], "{%y}");
}

/// The names come from the open library, also after another one was open.
#[gpui::test]
fn a_paper_without_metadata_keeps_the_names_of_its_files(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-no-metadata").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    fixture
        .open_db()
        .unwrap()
        .execute_batch(
            "INSERT INTO libraries(id, type, group_id, name) VALUES(2, 'group', 99, 'Lab group');
             INSERT INTO items(key, item_type, library_id, title, data, date_added, date_modified)
               VALUES('BARE0001', 'document', 2, '', '{}', '2026', '2026')",
        )
        .unwrap();
    let mut rig = open(cx, &fixture);
    assert!(rig.shows("pattern-result Smith - 2020 - Quiet rooms.pdf"));
    rig.state.update(rig.cx, |s, cx| s.switch_library(2, zn_ui_state::LibraryView::MyLibrary, cx));
    rig.cx.run_until_parked();
    assert!(rig.shows("pattern-result The file keeps its name"));
}

#[gpui::test]
fn a_mistake_is_shown_and_not_saved(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-mistake").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);

    rig.type_in(PAPERS, "{%a");
    assert!(rig.shows("pattern-result Not saved: unfinished placeholder"));
    rig.cx.simulate_keystrokes("enter");
    rig.click(FILE_NAME);
    assert_eq!(rig.saved()[1], "");

    rig.type_in(FILE_NAME, "{{ autor }}");
    assert!(rig.shows("pattern-result Not saved: unknown name: autor"));
    rig.type_in(FILE_NAME, r#"{{ authors max="1" }} {{ volume prefix="vol. " }}"#);
    assert!(rig.shows("pattern-result Smith.pdf"));
    rig.click(PAPERS);
    assert_ne!(rig.saved()[0], DEFAULT_FILE_NAME);

    // An empty field for file names or AI notes goes back to the default.
    rig.type_in(FILE_NAME, "");
    assert!(rig.shows("pattern-result Smith - 2020 - Quiet rooms.pdf"));
    rig.click(PAPERS);
    assert_eq!(rig.saved()[0], DEFAULT_FILE_NAME);
    rig.type_in(AI_NOTES, "Notes {%y}");
    rig.click(FILE_NAME);
    assert_eq!(rig.saved()[2], "Notes {%y}");
    rig.type_in(AI_NOTES, "");
    rig.click(FILE_NAME);
    assert_eq!(rig.saved()[2], zn_ui_state::DEFAULT_AGENT_FOLDER);
    assert!(rig.shows("pattern-result AGENTS Smith 2020 Quiet rooms/AGENTS.md"));
}

/// "Apply ZotMoov defaults" changes the pattern while the field shows the old one.
#[gpui::test]
fn a_pattern_changed_elsewhere_is_not_overwritten(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-elsewhere").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);
    rig.type_in(PAPERS, "{%a}");
    rig.click(FILE_NAME);
    assert_eq!(rig.saved()[1], "{%a}");

    rig.state.update(rig.cx, |s, cx| {
        let patch = StoragePatch { subfolder: Some("{%y}".to_owned()), ..Default::default() };
        s.save_attachment_storage(patch, cx);
    });
    rig.cx.run_until_parked();
    assert!(rig.shows("pattern-result 2020/"));
    rig.click(PAPERS);
    rig.click(FILE_NAME);
    assert_eq!(rig.saved()[1], "{%y}");
}

#[gpui::test]
fn an_example_can_be_copied_but_not_changed(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-example").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);
    let key = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };

    rig.click("text-input e.g., Subfolder for papers");
    rig.cx.simulate_input("x");
    rig.cx.simulate_keystrokes(&format!("{key}-a {key}-x backspace"));
    rig.cx.simulate_keystrokes(&format!("{key}-a {key}-c"));
    let copied = rig.cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some(r#"{{ creators max="1" }}/{{ year }}"#));

    rig.click(PAPERS);
    rig.cx.simulate_keystrokes(&format!("{key}-v"));
    rig.cx.run_until_parked();
    assert!(rig.shows("pattern-result Smith/2020/"));
}

/// In the whole window, a field that is left keeps the new pattern, also the second time, and
/// quitting Zinc saves the pattern in the field that has the cursor.
#[gpui::test]
fn a_field_that_is_left_shows_what_was_saved(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-left").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let (mut rig, app) = open_in(cx, &fixture, zn_gpui_app::ZincApp::new);
    for (pattern, result) in [
        ("{%y}", "pattern-result 2020/"),
        ("{%a}", "pattern-result Smith/"),
        ("{%a}/{%y}", "pattern-result Smith/2020/"),
    ] {
        rig.type_in(PAPERS, pattern);
        rig.click(AI_NOTES);
        assert_eq!(rig.saved()[1], pattern);
        assert!(rig.shows(result), "{pattern}");
    }

    rig.type_in(FILE_NAME, "{%t}");
    assert_eq!(rig.saved()[0], DEFAULT_FILE_NAME);
    app.update(rig.cx, |app, cx| app.flush_pending_edits(cx));
    assert_eq!(rig.saved()[0], "{%t}");

    rig.type_in(FILE_NAME, "{%t");
    app.update(rig.cx, |app, cx| app.flush_pending_edits(cx));
    assert_eq!(rig.saved()[0], "{%t}", "a pattern with a mistake is not saved");
}
