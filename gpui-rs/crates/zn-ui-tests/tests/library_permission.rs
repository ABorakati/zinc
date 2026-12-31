//! A program wants to change the library: the question in the real app, over a real connection, and
//! the list of allowed programs in Settings.

use std::time::Duration;

use gpui::{AppContext as _, Entity, IntoElement, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, point, px, size};
use serde_json::{Value, json};
use zn_gpui_app::ZincApp;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_chrome::question::ARM_AFTER;
use zn_ui_state::{ActiveDialog, AppState};

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    url: String,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open<'a>(cx: &'a mut TestAppContext, label: &str) -> Rig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let mut state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), true).expect("open");
    state.suppress_startup_connector_prompt();
    state.open_dialog = None;
    let (url, _) = state.local_server_access().expect("local server");
    cx.update(|cx| cx.set_global(state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| state));
    let for_app = state.clone();
    let (app, cx) = cx.add_window_view(move |_, cx| ZincApp::new(for_app, cx));
    cx.update(|window, _| window.activate_window());
    let mut rig = Rig { cx, app, state, url, _fixture: fixture, _env: env };
    rig.tick();
    rig
}

/// One request of a program. Returns the status and the body.
fn send(method: &str, url: &str, headers: &[(&str, &str)], body: &Value) -> (u16, String, String) {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut request = ureq::http::Request::builder().method(method).uri(url).header("Content-Type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut answer = agent.run(request.body(body.to_string()).unwrap()).expect("answer");
    let id = answer.headers().get("zotero-server-id").map_or("", |id| id.to_str().unwrap()).to_owned();
    (answer.status().as_u16(), id, answer.body_mut().read_to_string().unwrap())
}

impl Rig<'_> {
    fn tick(&mut self) {
        self.state.update(self.cx, |st, cx| st.poll_service_events(cx));
        self.cx.run_until_parked();
        let app = self.app.clone();
        self.cx.draw(point(px(0.), px(0.)), size(px(1280.), px(900.)), move |_, _| app.into_element());
        self.cx.run_until_parked();
    }

    fn question_open(&self) -> bool {
        self.cx.read(|cx| matches!(self.state.read(cx).open_dialog, Some(ActiveDialog::Question(_))))
    }

    fn press(&mut self, selector: &'static str) {
        let at = self.cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}")).center();
        self.cx.simulate_click(at, Modifiers::none());
        self.cx.run_until_parked();
    }

    /// A program asks for a key on its own thread, and the question appears.
    fn program_asks(&mut self, name: &str) -> std::thread::JoinHandle<(u16, String, String)> {
        let (_, id, _) = send("GET", &format!("{}/api/", self.url), &[], &Value::Null);
        let (url, body) = (format!("{}/api/local/authorize", self.url), json!({ "appName": name }));
        let asked = std::thread::spawn(move || send("POST", &url, &[("Zotero-Server-ID", &id)], &body));
        for _ in 0..500 {
            self.tick();
            if self.question_open() {
                return asked;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no question");
    }

    fn wait(&mut self) {
        self.cx.executor().advance_clock(ARM_AFTER);
        self.tick();
    }
}

#[gpui::test]
fn only_a_deliberate_press_lets_a_program_change_the_library(cx: &mut TestAppContext) {
    let mut rig = open(cx, "library-permission");

    let asked = rig.program_asks("Notes Tool");
    rig.press("question-always");
    assert!(rig.question_open(), "a click meant for what was there a moment ago");
    rig.wait();
    // A button takes Enter and Space when they are released.
    for key in "enter space y tab tab b space tab tab tab enter space".split(' ') {
        rig.cx.simulate_keystrokes(key);
        rig.cx.simulate_event(KeyUpEvent { keystroke: Keystroke::parse(key).unwrap() });
        rig.cx.run_until_parked();
    }
    rig.tick();
    assert!(rig.question_open(), "typing says neither yes nor no");
    rig.press("question-always");
    assert!(rig.question_open(), "somebody typed a moment ago");
    rig.wait();
    rig.press("question-always");
    assert!(!rig.question_open());
    let (status, id, body) = asked.join().unwrap();
    assert_eq!(status, 200, "{body}");
    let key = serde_json::from_str::<Value>(&body).unwrap()["key"].as_str().unwrap().to_owned();

    let items = format!("{}/api/users/0/items", rig.url);
    let headers = [("Zotero-Server-ID", id.as_str()), ("Zotero-API-Key", key.as_str())];
    let book = json!([{ "itemType": "book", "title": "From a program" }]);
    assert_eq!(send("POST", &items, &headers, &book).0, 200);

    // The list in Settings, and the end of the permission.
    rig.state.update(rig.cx, |st, cx| st.open_settings(Some("integrations"), cx));
    rig.state.update(rig.cx, |st, cx| {
        st.settings_query = "programs permission".to_owned();
        cx.notify();
    });
    rig.tick();
    rig.tick();
    let programs = rig.cx.read(|cx| rig.state.read(cx).local_api_programs.clone());
    assert_eq!(programs.len(), 1);
    assert_eq!(programs[0].program, "Notes Tool");
    rig.press("local-api-remove-0");
    rig.tick();
    assert!(rig.cx.read(|cx| rig.state.read(cx).local_api_programs.is_empty()));
    assert!(rig.cx.debug_bounds("local-api-program-0").is_none(), "gone from the list");
    assert_eq!(send("POST", &items, &headers, &book).0, 401, "and the key with it");

    // Escape is a no.
    let asked = rig.program_asks("Notes Tool");
    rig.cx.simulate_keystrokes("escape");
    rig.tick();
    assert!(!rig.question_open());
    assert_eq!(asked.join().unwrap().0, 403);
}
