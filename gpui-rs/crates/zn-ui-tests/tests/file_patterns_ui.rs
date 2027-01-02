//! Settings > Files: the names of files and folders, with examples from the library.

use gpui::{AppContext as _, Entity, KeyUpEvent, Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_settings::SettingsView;
use zn_ui_state::{AppState, DEFAULT_FILE_NAME, StoragePatch};

const FILE_NAME: &str = "text-input File name";
const PAPERS: &str = "text-input Subfolder for papers";
const AI_NOTES: &str = "text-input Subfolder for AI notes";

/// The names of elements live as long as the program.
fn leaked(name: String) -> &'static str {
    Box::leak(name.into_boxed_str())
}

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
        s.settings_query = "file folder names template".to_owned();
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

    /// Choose the entry `at` in the list of names of a setting. The last one is "Own format…".
    fn choose(&mut self, setting: usize, at: usize) {
        self.click(leaked(format!("file-pattern-{setting}")));
        self.click(leaked(format!("file-pattern-{setting}-opt-{at}")));
    }

    /// Go to the template of the three settings.
    fn show_templates(&mut self) {
        for (setting, own_format) in [6, 5, 3].into_iter().enumerate() {
            self.choose(setting, own_format);
            self.click(leaked(format!("pattern-text-{setting}")));
        }
    }

    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        if keys.ends_with("enter") {
            self.cx.simulate_event(KeyUpEvent { keystroke: Keystroke::parse("enter").unwrap() });
        }
        self.cx.run_until_parked();
    }

    fn drag(&mut self, from: &'static str, to: &'static str) {
        let [from, to] = [from, to].map(|name| self.cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not shown")).center());
        self.cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        for at in [from + point(px(8.), px(1.)), to] {
            self.cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
            self.cx.run_until_parked();
        }
        self.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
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
    assert!(rig.shows("pattern-result AGENTS Smith 2020 Quiet rooms/"));

    rig.show_templates();
    // The results follow the typing. The AI notes are not put into the subfolder for papers. Nothing is saved yet.
    rig.type_in(PAPERS, "{%a}/{%y}");
    assert!(rig.shows("pattern-result Smith/2020/"));
    assert!(rig.shows("pattern-result AGENTS Smith 2020 Quiet rooms/"));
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

    rig.show_templates();
    rig.type_in(PAPERS, "{%a");
    assert!(rig.shows("pattern-mistake Not saved: unfinished placeholder"));
    rig.cx.simulate_keystrokes("enter");
    rig.click(FILE_NAME);
    assert_eq!(rig.saved()[1], "");

    rig.type_in(FILE_NAME, "{{ autor }}");
    assert!(rig.shows("pattern-mistake Not saved: unknown name: autor"));
    rig.type_in(FILE_NAME, r#"{{ authors max="1" }} {{ volume prefix="vol. " }}"#);
    assert!(rig.shows("pattern-result Smith.pdf"));
    rig.click(PAPERS);
    assert_ne!(rig.saved()[0], DEFAULT_FILE_NAME);

    // An empty field for file names or AI notes goes back to the default.
    rig.type_in(FILE_NAME, "");
    assert!(rig.shows("pattern-result Smith - 2020 - Quiet rooms.pdf"));
    rig.click(PAPERS);
    assert_eq!(rig.saved()[0], DEFAULT_FILE_NAME);
    assert!(!rig.shows(FILE_NAME), "the default is one of the names in the list");
    rig.type_in(AI_NOTES, "Notes {%y}");
    rig.click(PAPERS);
    assert_eq!(rig.saved()[2], "Notes {%y}");
    rig.type_in(AI_NOTES, "");
    rig.click(PAPERS);
    assert_eq!(rig.saved()[2], zn_ui_state::DEFAULT_AGENT_FOLDER);
    assert!(rig.shows("pattern-result AGENTS Smith 2020 Quiet rooms/"));
}

/// "Apply ZotMoov defaults" changes the pattern while the field shows the old one.
#[gpui::test]
fn a_pattern_changed_elsewhere_is_not_overwritten(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-elsewhere").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);
    rig.show_templates();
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

    // Another program writes the settings while a text is not saved yet. This window does not hear of it.
    rig.type_in(PAPERS, "{%a}");
    let patch = StoragePatch { subfolder: Some("{%t}".to_owned()), ..Default::default() };
    zn_db::files::storage::set_storage(fixture.db_path_str().ok(), &patch).unwrap();
    rig.click(FILE_NAME);
    assert_eq!(rig.saved()[1], "{%t}");
    assert!(rig.shows("pattern-result Quiet rooms/"));
}

#[gpui::test]
fn an_example_can_be_copied_but_not_changed(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-example").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);
    let key = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };

    rig.show_templates();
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
    rig.show_templates();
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

#[gpui::test]
fn a_name_is_chosen_from_the_list(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-list").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);
    assert!(!rig.shows(FILE_NAME), "no template is shown before one asks for it");

    rig.choose(0, 1);
    assert!(rig.saved()[0].starts_with("{{ year"));
    assert!(rig.shows("pattern-result 2020 - Smith - Quiet rooms.pdf"));
    rig.choose(1, 2);
    assert_eq!(rig.saved()[1], r#"{{ creators max="1" }}/{{ year }}"#);
    assert!(rig.shows("pattern-result Smith/2020/"));

    // The citation key is the one in the item pane. It was made from the formula, and then it is pinned.
    rig.choose(0, 5);
    assert_eq!(rig.saved()[0], "{{ citationKey }}");
    let key = rig.cx.read(|cx| rig.state.read(cx).bbt_key_info("NEWER001")).unwrap().0;
    assert!(key.starts_with("smith"), "{key}");
    assert!(rig.shows(leaked(format!("pattern-result {key}.pdf"))));
    rig.state.update(rig.cx, |s, cx| s.bbt_pin_citekey("NEWER001", Some("myKey"), cx));
    rig.cx.run_until_parked();
    assert!(rig.shows("pattern-result myKey.pdf"));

    // A click beside the list and Escape close it and change nothing.
    rig.click("file-pattern-0");
    assert!(rig.shows("file-pattern-0-opt-0"));
    rig.click("settings-example-paper");
    assert!(!rig.shows("file-pattern-0-opt-0"));
    rig.click("file-pattern-0");
    rig.click("file-pattern-0");
    assert!(!rig.shows("file-pattern-0-opt-0"), "a second click closes the list");
    rig.click("file-pattern-0");
    rig.press("escape");
    assert!(!rig.shows("file-pattern-0-opt-0"));
    assert_eq!(rig.saved()[0], "{{ citationKey }}");

    // With the keyboard: the first entry is the default.
    rig.click("file-pattern-0");
    rig.press("down enter");
    assert_eq!(rig.saved()[0], DEFAULT_FILE_NAME);
}

#[gpui::test]
fn a_name_is_put_together_from_parts(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-parts").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);

    // Looking at the parts changes nothing.
    rig.choose(0, 6);
    assert!(rig.shows("name-part-0-2"));
    assert_eq!(rig.saved()[0], DEFAULT_FILE_NAME);

    // The year goes to the front, and the separators stay where they were.
    rig.drag("name-part-0-1", "name-part-0-0");
    assert!(rig.shows("pattern-result 2020 - Smith - Quiet rooms.pdf"));
    assert_eq!(
        rig.saved()[0],
        r#"{{ year suffix=" - " }}{{ firstCreator truncate="50" suffix=" - " }}{{ title truncate="100" }}"#
    );
    rig.press("shift-right shift-right");
    assert!(rig.shows("pattern-result Smith - Quiet rooms - 2020.pdf"), "the part keeps the focus");
    rig.press("shift-left shift-left shift-tab");

    // Options of the authors: only the first one, with a space behind.
    rig.press("tab tab enter");
    assert!(rig.shows("name-part-panel"));
    rig.click("name-part-which-1");
    rig.click("name-part-option-1");
    rig.click("name-part-option-1-opt-1");
    assert!(rig.shows("pattern-result 2020 - Smith Quiet rooms.pdf"));
    assert!(rig.shows("name-part-panel"), "a choice leaves the options open");
    let first = rig.saved()[0].clone();
    assert!(first.contains(r#"{{ authors max="1" truncate="50" suffix=" " }}"#), "{first}");

    // A text of one's own. What the template cannot hold is refused.
    rig.click("name-part-option-1");
    rig.click("name-part-option-1-opt-6");
    rig.type_in("text-input Text after", "/");
    assert!(rig.shows("pattern-mistake This text cannot contain / or \\."));
    rig.type_in("text-input Text after", "\"'");
    assert!(rig.shows("pattern-mistake This text cannot contain both \" and '."));
    rig.type_in("text-input Text after", " wrote ");
    assert!(rig.shows("pattern-result 2020 - Smith wrote Quiet rooms.pdf"));
    rig.press("escape");
    assert!(!rig.shows("name-part-panel"));
    assert!(rig.saved()[0].contains(r#"suffix=" wrote ""#));

    // Remove and add.
    rig.press("delete");
    assert!(rig.shows("pattern-result 2020 - Quiet rooms.pdf"));
    rig.click("name-part-add-0");
    rig.click("name-part-add-0-opt-7");
    assert!(rig.shows("name-part-0-2"));
    assert!(rig.saved()[0].ends_with(r#"{{ title truncate="100" suffix=" - " }}{{ citationKey }}"#), "{}", rig.saved()[0]);

    // A title that is cut.
    rig.click("name-part-0-1");
    rig.type_in("text-input Shorten to", "7");
    rig.click("name-part-0-0");
    assert!(rig.shows("name-part-panel"), "a click on another part opens that one");
    assert!(rig.saved()[0].contains(r#"{{ title truncate="7""#));
    rig.click("name-part-remove");
    rig.press("delete");
    rig.press("delete");
    assert!(rig.shows("name-part-0-0") && !rig.shows("name-part-0-1"), "the last part of a file name stays");

    rig.click("pattern-default-0");
    assert_eq!(rig.saved()[0], DEFAULT_FILE_NAME);
    assert!(!rig.shows("name-part-0-0"));

    // Folders, and a fixed text that is saved when Zinc leaves the page.
    rig.choose(1, 5);
    rig.click("name-part-add-1");
    rig.click("name-part-add-1-opt-2");
    rig.click("name-part-add-1");
    rig.click("name-part-add-1-opt-12");
    rig.click("name-part-add-1");
    rig.click("name-part-add-1-opt-11");
    rig.cx.simulate_input("50% read");
    rig.cx.run_until_parked();
    assert!(rig.shows("pattern-result 2020/50% read/"));
    rig.state.update(rig.cx, |s, cx| {
        s.settings_query.clear();
        s.open_settings(Some("general"), cx);
    });
    rig.cx.run_until_parked();
    assert_eq!(rig.saved()[1], r#"{{ year }}/{{ "50% read" }}"#);
}

#[gpui::test]
fn a_template_that_the_parts_cannot_show_stays_as_it_is(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-only-text").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let condition = "{{ year }}{{ if volume }} ({{ volume }}){{ endif }}";
    let patch = StoragePatch {
        file_pattern: Some(condition.to_owned()),
        subfolder: Some("{%a}/{%y}".to_owned()),
        ..Default::default()
    };
    zn_db::files::storage::set_storage(fixture.db_path_str().ok(), &patch).unwrap();
    let mut rig = open(cx, &fixture);
    assert!(rig.shows(FILE_NAME) && rig.shows(PAPERS) && rig.shows("pattern-only-text"));
    assert!(rig.shows("pattern-result 2020.pdf") && rig.shows("pattern-result Smith/2020/"));

    // Looking at everything changes nothing.
    rig.click(FILE_NAME);
    rig.click(PAPERS);
    rig.choose(0, 6);
    rig.choose(1, 5);
    rig.press("enter");
    assert_eq!(&rig.saved()[..2], [condition, "{%a}/{%y}"]);
    assert!(!rig.shows("pattern-parts-0"), "there is no way to the parts");

    // A text that the parts can show has one.
    rig.type_in(FILE_NAME, "{{  year  }}, {{title}}");
    rig.click("pattern-parts-0");
    assert!(rig.shows("name-part-0-2") && !rig.shows(FILE_NAME));
    assert_eq!(rig.saved()[0], "{{  year  }}, {{title}}");
}

/// The library is not asked again for each picture of the page, only after something changed.
#[gpui::test]
fn the_examples_are_read_once(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::empty("file-patterns-read-once").unwrap();
    add_paper(&fixture, "NEWER001", "Smith", 2020, "Quiet rooms");
    let mut rig = open(cx, &fixture);
    rig.show_templates();
    fixture.open_db().unwrap().execute("UPDATE items SET year = 1999", &[]).unwrap();
    rig.type_in(FILE_NAME, "{{ year }}");
    assert!(rig.shows("pattern-result 2020.pdf"));
    rig.state.update(rig.cx, |_, cx| cx.notify());
    rig.cx.run_until_parked();
    assert!(rig.shows("pattern-result 1999.pdf"));
}
