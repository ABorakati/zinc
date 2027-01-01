//! Every keyboard shortcut, pressed as real keys in the real `ZincApp` window, with a check of what
//! a person then sees. The focus is set with a mouse click wherever a person would set it so.
//!
//! The tables of [`Case`]s drive it; [`every_shortcut_has_a_case`] fails when a command, a fixed
//! shortcut of the Settings page or a reader key has none. Keys come from the registry's defaults.
//! The main key is Ctrl, or Cmd where these tests run on a Mac.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    Action, AppContext as _, ClipboardItem, Entity, Focusable as _, Keystroke, Modifiers,
    MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px, size,
};
use serde_json::{Value, json};
use zn_base::traits::{SqlBackend, SqlValue};
use zn_db::db::items::{CreateItemOptions, create_item, get_item_detail};
use zn_gpui_app::desktop::{HideApp, MinimizeActiveWindow};
use zn_gpui_app::{Quit, ZincApp};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_reader::controls::{ReaderKey, print_command, reader_key};
use zn_ui_reader::{ReadAloudProbe, ReaderKeysProbe, ReaderView};
use zn_ui_settings::ALL_SHORTCUTS;
use zn_ui_state::{
    ActiveTab, AppState, COMMANDS, Chord, CiteEngine, LibraryView, platform_keys_for,
};

const MAC: bool = cfg!(target_os = "macos");
/// The main shortcut key as the platform the test runs on spells it.
const MAIN: &str = if MAC { "cmd" } else { "ctrl" };
const IMAGE: &str = "KEYSIMG1";
const ATT: &str = seed_keys::ATT_LANCET_PDF;

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    /// A key press ran since the last frame was drawn. See `press` and `ensure_drawn`.
    stale: bool,
    _env: EnvIsolationGuard,
}

/// One row of the table: what it covers, and the start, keys and check.
struct Case {
    /// Command ids, `ALL_SHORTCUTS` labels and `ReaderKey::` names.
    covers: &'static [&'static str],
    /// Why the result cannot be seen in a test; the case then checks as far as it can.
    impossible: Option<&'static str>,
    run: fn(&mut Rig),
}

const fn case(covers: &'static [&'static str], run: fn(&mut Rig)) -> Case {
    Case {
        covers,
        impossible: None,
        run,
    }
}

const fn partly(covers: &'static [&'static str], why: &'static str, run: fn(&mut Rig)) -> Case {
    Case {
        covers,
        impossible: Some(why),
        run,
    }
}

fn rig(cx: &mut TestAppContext) -> Rig<'_> {
    let fixture = TempLibraryFixture::seeded("keyboard").expect("fixture");
    add_image(&fixture);
    let env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let mut app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    // Built in and offline, so copying a citation needs no download.
    app_state.cite_engine = CiteEngine::Hayagriva;
    app_state.cite_style = "apa".into();
    app_state.native_note_editor = true;
    app_state.auto_attach_pdfs = false;
    app_state.ask_before_trash = false;
    // A voice whose server is not running: nothing is played.
    let voice = &mut app_state.read_aloud.providers.kokoro;
    voice.enabled = true;
    voice.address = "http://127.0.0.1:9/v1".to_owned();
    voice.voices = "af_heart, af_bella".to_owned();
    app_state.read_aloud.voice = "kokoro:af_heart".to_owned();
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    vcx.simulate_resize(size(px(1500.), px(1500.)));
    let mut r = Rig {
        cx: vcx,
        app,
        state,
        fixture,
        stale: false,
        _env: env,
    };
    // The app installs the real system clipboard and paste; a test must leave the person's alone.
    r.state.update(r.cx, |s, _| {
        s.set_rich_clipboard_writer(Arc::new(|_, _| false));
        s.set_rich_clipboard_reader(Arc::new(|| (None, None)));
        s.set_system_paste_fn(Arc::new(|| false));
    });
    // As the desktop app does when it shows its window.
    let app = r.app.clone();
    r.cx.update(|window, cx| {
        let handle = app.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    r.settle();
    r
}

/// A picture attached to a library item, for the image tab.
fn add_image(fixture: &TempLibraryFixture) {
    let path = fixture.dir.join("figure.png");
    image::RgbaImage::from_pixel(64, 48, image::Rgba([10, 90, 200, 255]))
        .save(&path)
        .expect("write the picture");
    let db = fixture.open_db().expect("db");
    let data = json!({
        "itemType": "attachment", "parentItem": seed_keys::ITEM_GPU, "title": "Figure",
        "linkMode": "imported_file", "contentType": "image/png"
    });
    let options = CreateItemOptions {
        key: Some(IMAGE.into()),
        now_iso: None,
    };
    create_item(&db, data.as_object().unwrap(), Some(1), options)
        .map_err(|e| e.to_string())
        .expect("image attachment");
    db.execute(
        "UPDATE attachments SET path = ? WHERE item_key = ?",
        &[
            SqlValue::Text(path.to_string_lossy().into_owned()),
            SqlValue::Text(IMAGE.to_owned()),
        ],
    )
    .expect("image path");
}

impl Rig<'_> {
    // ---- drawing, keys and the mouse

    fn draw(&mut self) {
        self.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(100));
        self.cx.run_until_parked();
        self.draw();
        // What the frame itself asked for, such as the focus it moved.
        self.cx.run_until_parked();
        self.stale = false;
    }

    /// Draw the frame a key press left undrawn, if any. Call it before reading bounds, hit
    /// testing a mouse event, or reading what the reader or an image view computes while drawing.
    fn ensure_drawn(&mut self) {
        if self.stale {
            self.settle();
        }
    }

    /// Press keys and let the work they start finish, without drawing a full 1500x1500 frame.
    /// GPUI draws a dirty window itself before it dispatches the next key
    /// (`Window::dispatch_key_event`), so consecutive presses see a frame that shows the effect of
    /// the one before. Anything that needs the frame after the last key (bounds, mouse events,
    /// the reader's and image view's probes, focus checks) goes through `ensure_drawn`.
    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.executor().advance_clock(Duration::from_millis(100));
        self.cx.run_until_parked();
        self.stale = true;
    }

    /// `ctrl-x` written for Windows and Linux, pressed with this platform's main key.
    fn main(&mut self, keys: &str) {
        self.press(&keys.replace("ctrl-", &format!("{MAIN}-")));
    }

    fn type_text(&mut self, text: &str) {
        let keys: Vec<String> = text
            .chars()
            .map(|c| {
                if c == ' ' {
                    "space".to_owned()
                } else {
                    c.to_string()
                }
            })
            .collect();
        self.press(&keys.join(" "));
    }

    /// The keys a command has now, as this platform presses them.
    fn chords(&self, id: &str) -> Vec<String> {
        self.cx.read(|cx| {
            self.state
                .read(cx)
                .shortcuts
                .chords(id)
                .iter()
                .map(Chord::to_gpui)
                .collect()
        })
    }

    /// Press the first default chord of a command.
    fn command(&mut self, id: &str) {
        let keys = self.chords(id);
        assert!(!keys.is_empty(), "{id} has keys");
        self.press(&keys[0]);
    }

    fn click_at(&mut self, at: Point<Pixels>) {
        self.ensure_drawn();
        self.cx
            .simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        self.settle();
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.ensure_drawn();
        self.cx.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        self.ensure_drawn();
        let bounds = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"));
        let window = self.cx.update(|window, _| window.viewport_size());
        assert!(
            bounds.center().y < window.height,
            "{selector} is below the window: {bounds:?}"
        );
        self.click_at(bounds.center());
    }

    fn update(&mut self, f: impl FnOnce(&mut AppState, &mut gpui::Context<AppState>)) {
        self.state.update(self.cx, f);
        self.settle();
    }

    fn read<R>(&self, f: impl FnOnce(&AppState) -> R) -> R {
        self.cx.read(|cx| f(self.state.read(cx)))
    }

    fn clipboard(&mut self) -> String {
        self.cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default()
    }

    fn set_clipboard(&mut self, text: &str) {
        self.cx
            .write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    }

    // ---- what a person sees

    fn tab(&self) -> ActiveTab {
        self.read(|s| s.active_tab.clone())
    }

    fn view(&self) -> LibraryView {
        self.read(|s| s.view.clone())
    }

    fn dialog(&self) -> Option<String> {
        self.read(|s| s.open_dialog.as_ref().map(|d| format!("{d:?}")))
    }

    fn selected(&self) -> Vec<String> {
        self.read(|s| s.selected_keys.clone())
    }

    fn primary(&self) -> Option<String> {
        self.read(|s| s.primary_selected.clone())
    }

    fn listed(&self, key: &str) -> bool {
        self.read(|s| s.items.iter().any(|i| i.key == key))
    }

    fn unread(&self, key: &str) -> bool {
        self.read(|s| {
            s.items
                .iter()
                .find(|i| i.key == key)
                .is_some_and(|i| s.is_unread(i))
        })
    }

    fn tags(&self, key: &str) -> BTreeSet<String> {
        let db = self.fixture.open_db().expect("db");
        let detail = get_item_detail(&db as &dyn SqlBackend, key)
            .expect("detail")
            .expect("item");
        detail.data["tags"]
            .as_array()
            .map(|tags| {
                tags.iter()
                    .filter_map(|t| t["tag"].as_str().or_else(|| t.as_str()).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn search_focused(&mut self) -> bool {
        self.ensure_drawn();
        let app = self.app.clone();
        self.cx.update(|window, cx| {
            app.read(cx)
                .test_items_pane()
                .read(cx)
                .search_has_focus(window, cx)
        })
    }

    fn search_text(&self) -> String {
        self.cx
            .read(|cx| self.app.read(cx).test_items_pane().read(cx).search_text(cx))
    }

    // ---- where the keyboard is

    /// Back to the library with nothing open, filtered or selected.
    fn reset(&mut self) {
        let overlay = self
            .cx
            .read(|cx| self.app.read(cx).test_overlay_host().clone());
        self.cx
            .update(|_, cx| overlay.update(cx, |o, cx| o.close_dialog(cx)));
        self.update(|s, cx| {
            s.open_dialog = None;
            s.open_menu = None;
            s.tabs_switcher_open = false;
            let tabs: Vec<ActiveTab> = s.tab_order();
            for tab in tabs.into_iter().filter(|t| *t != ActiveTab::Library) {
                s.active_tab = tab;
                s.close_active_tab(cx);
            }
            s.activate_library_tab(None, cx);
            s.left_open = true;
            s.right_open = true;
            s.set_view(LibraryView::MyLibrary, cx);
            s.clear_all_active_filters(cx);
            s.clear_selection(cx);
        });
        let pane = self
            .cx
            .read(|cx| self.app.read(cx).test_items_pane().clone());
        pane.update(self.cx, |_, cx| cx.notify());
        self.settle();
    }

    /// Click the first item of the list (card row 0 is the heading of its group).
    fn focus_list(&mut self) {
        let row = if self.shown("card-surface-1") {
            "card-surface-1"
        } else {
            "table-row-0"
        };
        self.click(row);
    }

    /// Click the list, then select `key` (the click leaves the keyboard there).
    fn select(&mut self, key: &str) {
        self.focus_list();
        self.update(|s, cx| {
            let index = s
                .items
                .iter()
                .position(|i| i.key == key)
                .expect("listed item");
            s.select_item(key.to_owned(), index, false, false, cx);
        });
    }

    /// Click the first collection: it is shown, and the sidebar has the keyboard.
    fn focus_sidebar(&mut self) {
        self.click("col-row-0");
    }

    /// Click the top of the details pane.
    fn focus_details(&mut self) {
        self.ensure_drawn();
        let header = self
            .cx
            .debug_bounds("ip-header")
            .expect("the item pane header");
        self.click_at(point(header.left() + px(3.), header.top() + px(3.)));
    }

    fn reader(&self) -> Entity<ReaderView> {
        let reader = self
            .cx
            .read(|cx| self.app.read(cx).active_reader_for_test(cx));
        reader.unwrap_or_else(|| {
            let open = self.read(|s| {
                s.reader_tabs
                    .iter()
                    .map(|t| t.id.clone())
                    .collect::<Vec<_>>()
            });
            panic!("no reader view: tab {:?}, open {open:?}", self.tab())
        })
    }

    /// Open the demo article, in the page view unless `reading`, and click beside its text.
    fn focus_pdf(&mut self, reading: bool) {
        self.update(|s, cx| {
            s.open_attachment_tab(ATT, "Full Text PDF", seed_keys::ITEM_LANCET, cx)
        });
        for _ in 0..100 {
            self.settle();
            let reader = self.reader();
            if self.cx.read(|cx| reader.read(cx).is_ready_for_test()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let reader = self.reader();
        reader.update(self.cx, |v, cx| {
            v.set_reading_view(reading, cx);
            v.set_sidebar_open_for_test(false, cx);
        });
        self.settle();
        let at = if reading {
            let pane = self
                .cx
                .debug_bounds("reader-reading-pane")
                .expect("the Reading View");
            point(pane.left() + px(4.), pane.top() + px(200.))
        } else {
            // The margin, a fifth of the way down.
            self.on_page(0.02, 0.2)
        };
        self.click_at(at);
        assert!(
            matches!(self.tab(), ActiveTab::Reader(_)),
            "the click at {at:?} left the document for {:?}",
            self.tab()
        );
    }

    fn on_page(&mut self, x: f32, y: f32) -> Point<Pixels> {
        self.ensure_drawn();
        let reader = self.reader();
        let page = self
            .cx
            .read(|cx| reader.read(cx).page_bounds_for_test(0))
            .expect("the first page is drawn");
        point(
            page.left() + page.size.width * x,
            page.top() + page.size.height * y,
        )
    }

    /// The first two words of the `n`th line of body text on page 1: where each one is.
    fn pdf_words(&mut self, n: usize) -> [(Point<Pixels>, Point<Pixels>); 2] {
        self.ensure_drawn();
        let reader = self.reader();
        let words = self.cx.read(|cx| reader.read(cx).page_words_for_test(0));
        let pair = words
            .windows(2)
            .filter(|w| w[0].line == w[1].line && w[0].y > 0.25 && !w[0].vertical)
            // One pair for each line.
            .scan(None, |last, w| {
                Some((last.replace(w[0].line) != Some(w[0].line)).then_some(w))
            })
            .flatten()
            .nth(n)
            .unwrap_or_else(|| panic!("line {n} of {} words", words.len()));
        [0, 1].map(|i| {
            let w = &pair[i];
            let y = w.y + w.h * 0.5;
            (
                self.on_page(w.x + w.w * 0.2, y),
                self.on_page(w.x + w.w * 0.8, y),
            )
        })
    }

    /// Drag over the first two words of the `n`th line of body text.
    fn select_pdf_text(&mut self, n: usize) {
        let [(a, _), (_, b)] = self.pdf_words(n);
        self.cx
            .simulate_mouse_down(a, MouseButton::Left, Modifiers::default());
        self.settle();
        self.cx
            .simulate_mouse_move(b, MouseButton::Left, Modifiers::default());
        self.settle();
        self.cx
            .simulate_mouse_up(b, MouseButton::Left, Modifiers::default());
        self.settle();
    }

    fn probe(&mut self) -> ReaderKeysProbe {
        self.ensure_drawn();
        let reader = self.reader();
        self.cx.read(|cx| reader.read(cx).keys_probe_for_test(cx))
    }

    fn read_aloud(&mut self) -> Option<ReadAloudProbe> {
        self.ensure_drawn();
        let reader = self.reader();
        self.cx
            .read(|cx| reader.read(cx).read_aloud_probe_for_test())
    }

    fn annotations(&mut self) -> usize {
        self.ensure_drawn();
        let reader = self.reader();
        self.cx
            .read(|cx| reader.read(cx).annotations_for_test().len())
    }

    /// Open a new note in a tab and click into its editor; returns the note's key.
    fn focus_note(&mut self) -> String {
        let mut key = None;
        self.update(|s, cx| key = s.create_and_open_note_tab(Some("Keys"), None, cx));
        self.settle();
        self.click("rich-editor");
        key.expect("a new note")
    }

    /// The note as saved, after the save delay.
    fn stored_note(&mut self, key: &str) -> String {
        self.cx
            .executor()
            .advance_clock(Duration::from_millis(1100));
        self.settle();
        let db = self.fixture.open_db().expect("db");
        let detail = get_item_detail(&db as &dyn SqlBackend, key)
            .expect("detail")
            .expect("note");
        detail
            .data
            .get("note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    /// Whether `action` is run by `keys`, without running what the desktop app does for it.
    fn reaches<A: Action>(&mut self, keys: &str) -> bool {
        let heard = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&heard);
        self.cx.update(|_, cx| {
            cx.on_action(move |_: &A, _| flag.store(true, Ordering::SeqCst));
        });
        self.press(keys);
        heard.load(Ordering::SeqCst)
    }
}

fn run(cases: &[Case], cx: &mut TestAppContext) {
    let mut r = rig(cx);
    for case in cases {
        // Named on failure: `--nocapture` also lists the order.
        println!(
            "case: {:?} {}",
            case.covers,
            case.impossible.unwrap_or_default()
        );
        r.reset();
        (case.run)(&mut r);
    }
}

// ------------------------------------------------------------------------------------ the library

const LIBRARY: &[Case] = &[
    case(&["library.select_all"], |r| {
        r.focus_list();
        assert_eq!(r.selected().len(), 1, "one click selects one item");
        r.command("library.select_all");
        assert_eq!(
            r.selected().len(),
            r.read(|s| s.items.len()),
            "Select All in the list"
        );
    }),
    case(
        &["library.copy_citation", "library.copy_bibliography"],
        |r| {
            for place in ["list", "sidebar", "details"] {
                r.reset();
                r.select(seed_keys::ITEM_LANCET);
                match place {
                    "sidebar" => {
                        r.focus_sidebar();
                        r.update(|s, cx| s.set_view(LibraryView::MyLibrary, cx));
                        r.update(|s, cx| {
                            let index =
                                s.items.iter().position(|i| i.key == seed_keys::ITEM_LANCET);
                            let index = index.expect("Lancet");
                            s.select_item(
                                seed_keys::ITEM_LANCET.to_owned(),
                                index,
                                false,
                                false,
                                cx,
                            );
                        });
                    }
                    "details" => r.focus_details(),
                    _ => {}
                }
                r.set_clipboard("before");
                r.command("library.copy_bibliography");
                let bibliography = r.clipboard();
                assert!(
                    bibliography.contains("Patel"),
                    "{place}: bibliography: {bibliography}"
                );
                r.command("library.copy_citation");
                let citation = r.clipboard();
                assert!(citation.contains("Patel"), "{place}: citation: {citation}");
                assert!(citation.len() < bibliography.len(), "{place}: {citation}");
            }
        },
    ),
    case(&["library.advanced_search"], |r| {
        for place in ["list", "sidebar", "pdf"] {
            r.reset();
            match place {
                "list" => r.focus_list(),
                "sidebar" => r.focus_sidebar(),
                _ => r.focus_pdf(false),
            }
            r.command("library.advanced_search");
            assert_eq!(
                r.dialog().as_deref(),
                Some("SavedSearchBuilder"),
                "from the {place}"
            );
        }
    }),
    case(&["library.focus_search", "reader.find"], |r| {
        for place in ["list", "sidebar", "details", "pdf", "reading view", "note"] {
            r.reset();
            match place {
                "list" => r.focus_list(),
                "sidebar" => r.focus_sidebar(),
                // The details pane has a header only with an item selected.
                "details" => {
                    r.focus_list();
                    r.focus_details();
                }
                "pdf" => r.focus_pdf(false),
                "reading view" => r.focus_pdf(true),
                _ => {
                    r.focus_note();
                }
            }
            r.command("library.focus_search");
            assert!(r.search_focused(), "quick search from the {place}");
            assert_eq!(r.tab(), ActiveTab::Library, "from the {place}");
            r.type_text("zq");
            assert_eq!(
                r.search_text(),
                "zq",
                "typing from the {place} goes into the box"
            );
            r.main("ctrl-a");
            r.press("backspace");
        }
        // In the library the document search keys go to the same box.
        for place in ["list", "sidebar"] {
            r.reset();
            if place == "list" {
                r.focus_list()
            } else {
                r.focus_sidebar()
            }
            r.command("reader.find");
            assert!(r.search_focused(), "Find from the {place}");
        }
    }),
    case(&["library.new_item"], |r| {
        for place in ["list", "sidebar", "pdf", "note"] {
            r.reset();
            match place {
                "list" => r.focus_list(),
                "sidebar" => r.focus_sidebar(),
                "pdf" => r.focus_pdf(false),
                _ => {
                    r.focus_note();
                }
            }
            r.command("library.new_item");
            assert!(
                r.dialog().is_some_and(|d| d.starts_with("NewItem")),
                "from the {place}"
            );
            // Esc closes it, and the keys still arrive without another click.
            r.press("escape");
            assert_eq!(r.dialog(), None, "Esc from the {place}");
            r.command("library.new_item");
            assert!(r.dialog().is_some(), "again after Esc, from the {place}");
        }
    }),
    case(&["library.add_by_identifier"], |r| {
        r.focus_list();
        r.command("library.add_by_identifier");
        assert_eq!(r.dialog().as_deref(), Some("AddByIdentifier"));
        r.press("escape");
        // The list has the keyboard again.
        let before = r.primary();
        r.press("down");
        assert_ne!(r.primary(), before, "arrows work after closing a dialog");
    }),
    case(&["library.new_note"], |r| {
        r.focus_list();
        r.command("library.new_note");
        assert!(matches!(r.tab(), ActiveTab::Note(_)), "{:?}", r.tab());
    }),
    case(&["library.import"], |r| {
        r.focus_list();
        r.command("library.import");
        assert_eq!(r.dialog().as_deref(), Some("ImportFile"));
    }),
    case(&["library.import_clipboard"], |r| {
        // Only a Mac has a default; elsewhere the person chooses the keys.
        if r.chords("library.import_clipboard").is_empty() {
            let chord = Chord::parse("ctrl-alt-shift-y").unwrap();
            r.update(|s, cx| {
                s.set_shortcut("library.import_clipboard", &chord, false, cx)
                    .expect("free keys");
            });
        }
        r.focus_list();
        r.set_clipboard("@article{doe, title={Clipboard Paper}, author={Doe, Jane}, year={2024}}");
        r.command("library.import_clipboard");
        assert!(
            r.read(|s| s
                .collections
                .iter()
                .any(|c| c.name.starts_with("Clipboard import "))),
            "the clipboard became a new collection"
        );
        r.update(|s, cx| s.reset_all_shortcuts(cx));
    }),
    case(&["Open item PDF or primary attachment"], |r| {
        r.select(seed_keys::ITEM_LANCET);
        r.press("enter");
        assert!(matches!(r.tab(), ActiveTab::Reader(_)), "{:?}", r.tab());
    }),
    case(&["Move through items or sidebar rows"], |r| {
        r.focus_list();
        let first = r.primary();
        r.press("down");
        assert_ne!(r.primary(), first, "Down in the list");
        r.press("up");
        assert_eq!(r.primary(), first, "Up in the list");
        r.focus_sidebar();
        let row = r.view();
        r.press("down");
        assert_ne!(r.view(), row, "Down in the sidebar");
        r.press("up");
        assert_eq!(r.view(), row, "Up in the sidebar");
    }),
    case(&["Extend item selection"], |r| {
        r.focus_list();
        r.press("shift-down shift-down");
        assert_eq!(r.selected().len(), 3);
        r.press("shift-up");
        assert_eq!(r.selected().len(), 2);
    }),
    case(&["Jump to first / last row"], |r| {
        r.focus_list();
        let first = r.primary();
        r.press("end");
        let last = r.primary();
        assert_ne!(last, first, "End");
        r.press("down");
        assert_eq!(r.primary(), last, "nothing below the last row");
        r.press("home");
        assert_eq!(r.primary(), first, "Home");
        r.press("pagedown");
        assert_ne!(r.primary(), first, "PageDown");
        r.press("pageup");
        assert_eq!(r.primary(), first, "PageUp");
        r.focus_sidebar();
        r.press("home");
        assert_eq!(r.view(), LibraryView::MyLibrary, "Home in the sidebar");
        r.press("end");
        assert_ne!(r.view(), LibraryView::MyLibrary, "End in the sidebar");
    }),
    case(&["Collapse / expand attachments or collection"], |r| {
        r.select(seed_keys::ITEM_LANCET);
        let open = |r: &Rig| r.read(|s| s.expanded_items.contains(seed_keys::ITEM_LANCET));
        r.press("right");
        assert!(open(r), "Right opens the attachments");
        r.press("left");
        assert!(!open(r), "Left closes them");
        r.focus_sidebar();
        assert_eq!(
            r.view(),
            LibraryView::Collection(seed_keys::COL_CLINICAL.into())
        );
        let open = |r: &Rig| r.read(|s| s.expanded_collections.contains(seed_keys::COL_CLINICAL));
        let before = open(r);
        r.press(if before { "left" } else { "right" });
        assert_ne!(open(r), before, "the collection folds");
        r.press(if before { "right" } else { "left" });
        assert_eq!(open(r), before, "and back");
    }),
    case(&["Open / close all attachments or collections"], |r| {
        r.select(seed_keys::ITEM_LANCET);
        let open = |r: &Rig| r.read(|s| !s.expanded_items.is_empty());
        r.press("+");
        assert!(open(r), "+ opens all");
        r.press("-");
        assert!(!open(r), "- closes all");
        r.press("=");
        assert!(open(r), "= is + without Shift");
        r.press("-");
        r.focus_sidebar();
        let open = |r: &Rig| r.read(|s| !s.expanded_collections.is_empty());
        r.press("+");
        assert!(open(r), "+ in the sidebar");
        r.press("-");
        assert!(!open(r), "- in the sidebar");
    }),
    case(&["Rename the selected collection or saved search"], |r| {
        r.focus_sidebar();
        r.press("f2");
        let dialog = r.dialog().unwrap_or_default();
        assert!(dialog.contains("Rename"), "{dialog}");
    }),
    case(&["Move selected items to Trash", "Undo / redo"], |r| {
        r.select(seed_keys::ITEM_NEJM);
        r.press("delete");
        assert!(!r.listed(seed_keys::ITEM_NEJM), "Delete trashes it");
        r.main("ctrl-z");
        assert!(r.listed(seed_keys::ITEM_NEJM), "undo brings it back");
        r.main("ctrl-y");
        assert!(!r.listed(seed_keys::ITEM_NEJM), "redo");
        r.main("ctrl-z");
        r.main("ctrl-shift-z");
        assert!(!r.listed(seed_keys::ITEM_NEJM), "Ctrl+Shift+Z is redo too");
        r.main("ctrl-z");
        assert!(r.listed(seed_keys::ITEM_NEJM));
        // Mac keyboards send Backspace for their Delete key.
        r.select(seed_keys::ITEM_NEJM);
        r.press("backspace");
        assert!(!r.listed(seed_keys::ITEM_NEJM));
        r.main("ctrl-z");
        // With the question on, Enter answers it. Held a little longer, it does not open the next item.
        r.update(|s, _| s.ask_before_trash = true);
        r.select(seed_keys::ITEM_NEJM);
        r.press("delete");
        assert!(r.listed(seed_keys::ITEM_NEJM), "nothing happens before the answer");
        let tabs = r.read(|s| s.reader_tabs.len());
        r.press("enter");
        assert!(!r.listed(seed_keys::ITEM_NEJM) && r.dialog().is_none());
        assert_eq!(r.selected().len(), 1, "the next item");
        let keystroke = gpui::Keystroke::parse("enter").unwrap();
        r.cx.simulate_event(gpui::KeyDownEvent { keystroke, is_held: true, prefer_character_input: false });
        r.cx.run_until_parked();
        assert_eq!(r.read(|s| s.reader_tabs.len()), tabs);
        r.main("ctrl-z");
        // In the sidebar it asks before it deletes a collection.
        r.focus_sidebar();
        r.press("delete");
        let dialog = r.dialog().unwrap_or_default();
        assert!(dialog.starts_with("ConfirmDeleteCollection"), "{dialog}");
    }),
    case(&["Mark selected items read or unread"], |r| {
        r.select(seed_keys::ITEM_NEJM);
        let start = r.unread(seed_keys::ITEM_NEJM);
        r.press("space");
        assert_ne!(r.unread(seed_keys::ITEM_NEJM), start, "Space");
        r.press("m");
        assert_eq!(r.unread(seed_keys::ITEM_NEJM), start, "M");
    }),
    case(&["Toggle coloured tag at position 1–9"], |r| {
        r.select(seed_keys::ITEM_NEJM);
        assert!(r.tags(seed_keys::ITEM_NEJM).contains("Key Paper"));
        r.press("1");
        assert!(
            !r.tags(seed_keys::ITEM_NEJM).contains("Key Paper"),
            "1 removes the first colour"
        );
        r.press("2");
        assert!(
            r.tags(seed_keys::ITEM_NEJM).contains("Methodology"),
            "2 adds the second"
        );
    }),
    case(&["Clear active search or tag filter"], |r| {
        for place in ["list", "sidebar", "details"] {
            r.reset();
            match place {
                "list" => r.focus_list(),
                "sidebar" => r.focus_sidebar(),
                _ => {
                    r.focus_list();
                    r.focus_details();
                }
            }
            r.update(|s, cx| s.set_filter_query("Patel".into(), cx));
            r.press("escape");
            assert_eq!(
                r.read(|s| s.filter_query.clone()),
                "",
                "Esc clears search ({place})"
            );
            r.update(|s, cx| s.toggle_tag_filter("Review", cx));
            r.press("escape");
            assert!(
                r.read(|s| s.tag_filter.is_empty()),
                "Esc clears the tag filter ({place})"
            );
        }
    }),
];

// ------------------------------------------------------------------------------- tabs and window

/// Settings and a reader tab beside the library.
fn open_two_tabs(r: &mut Rig) {
    r.update(|s, cx| {
        s.open_attachment_tab(ATT, "Full Text PDF", seed_keys::ITEM_LANCET, cx);
        s.open_settings(None, cx);
        s.activate_library_tab(None, cx);
    });
}

/// Flips what `flag` reads, from the list, the reading page and, unless the keys mean something
/// else there, a note.
fn toggles(r: &mut Rig, id: &str, note: bool, flag: fn(&AppState) -> bool) {
    for place in ["list", "sidebar", "pdf", "note"] {
        if place == "note" && !note {
            continue;
        }
        r.reset();
        match place {
            "list" => r.focus_list(),
            "sidebar" => r.focus_sidebar(),
            "pdf" => r.focus_pdf(false),
            _ => {
                r.focus_note();
            }
        }
        let before = r.read(flag);
        r.command(id);
        assert_ne!(r.read(flag), before, "{id} from the {place}");
        r.command(id);
        assert_eq!(r.read(flag), before, "{id} back, from the {place}");
    }
}

const WINDOW: &[Case] = &[
    case(&["tabs.next", "tabs.previous"], |r| {
        for place in ["list", "sidebar", "pdf", "note"] {
            r.reset();
            open_two_tabs(r);
            match place {
                "list" => r.focus_list(),
                "sidebar" => r.focus_sidebar(),
                "pdf" => r.focus_pdf(false),
                _ => {
                    r.focus_note();
                }
            }
            // Each of the two default chords of each command.
            for (next, previous) in r
                .chords("tabs.next")
                .into_iter()
                .zip(r.chords("tabs.previous"))
            {
                let start = r.tab();
                r.press(&next);
                assert_ne!(r.tab(), start, "{next} from the {place}");
                r.press(&previous);
                assert_eq!(r.tab(), start, "{previous} from the {place}");
            }
        }
    }),
    case(
        &["tabs.new", "tabs.close", "Reopen the last closed tab"],
        |r| {
            r.focus_list();
            r.command("tabs.new");
            assert!(matches!(r.tab(), ActiveTab::NewTab(_)), "{:?}", r.tab());
            r.command("tabs.close");
            assert_eq!(r.tab(), ActiveTab::Library);
            r.focus_pdf(false);
            let reader = r.tab();
            r.command("tabs.close");
            assert_eq!(r.tab(), ActiveTab::Library, "closed the document");
            r.main("ctrl-shift-t");
            assert_eq!(r.tab(), reader, "and reopened it");
        },
    ),
    case(&["Go to tab 1–9 (9 is the last tab)"], |r| {
        open_two_tabs(r);
        r.focus_list();
        r.main("ctrl-2");
        assert!(matches!(r.tab(), ActiveTab::Reader(_)), "{:?}", r.tab());
        r.main("ctrl-9");
        assert_eq!(r.tab(), ActiveTab::Settings);
        r.main("ctrl-1");
        assert_eq!(r.tab(), ActiveTab::Library);
        // In an image tab the digits still go to tabs.
        r.update(|s, cx| s.open_attachment_tab(IMAGE, "Figure", seed_keys::ITEM_GPU, cx));
        r.main("ctrl-1");
        assert_eq!(r.tab(), ActiveTab::Library, "Ctrl+1 in an image tab");
    }),
    case(&["Search open and recently closed tabs"], |r| {
        r.focus_list();
        r.main("ctrl-;");
        assert!(r.read(|s| s.tabs_switcher_open));
        r.press("escape");
        assert!(!r.read(|s| s.tabs_switcher_open));
    }),
    case(&["Open a new window"], |r| {
        r.focus_list();
        let windows = r.cx.update(|_, cx| cx.windows().len());
        r.main("ctrl-alt-n");
        assert_eq!(r.cx.update(|_, cx| cx.windows().len()), windows + 1);
    }),
    case(&["app.settings"], |r| {
        for place in ["list", "sidebar", "pdf", "note"] {
            r.reset();
            match place {
                "list" => r.focus_list(),
                "sidebar" => r.focus_sidebar(),
                "pdf" => r.focus_pdf(false),
                _ => {
                    r.focus_note();
                }
            }
            r.command("app.settings");
            assert_eq!(r.tab(), ActiveTab::Settings, "from the {place}");
        }
    }),
    case(&["app.shortcut_help"], |r| {
        r.focus_list();
        for keys in r.chords("app.shortcut_help") {
            r.press(&keys);
            assert_eq!(r.dialog().as_deref(), Some("ShortcutHelp"), "{keys}");
            r.press("escape");
            assert_eq!(r.dialog(), None);
        }
    }),
    case(&["app.toggle_sidebar"], |r| {
        // In a note Ctrl+B is bold.
        toggles(r, "app.toggle_sidebar", false, |s| s.left_open);
        // Hiding the pane that has the keyboard does not leave the keys without a home.
        r.reset();
        r.focus_sidebar();
        r.command("app.toggle_sidebar");
        r.command("app.toggle_sidebar");
        assert!(
            r.read(|s| s.left_open),
            "shown again with no click in between"
        );
    }),
    case(&["app.toggle_item_pane"], |r| {
        toggles(r, "app.toggle_item_pane", false, |s| s.right_open)
    }),
    case(&["app.toggle_menubar"], |r| {
        toggles(r, "app.toggle_menubar", true, |s| s.show_menubar)
    }),
    case(&["app.layout_edit", "layout.undo"], |r| {
        r.focus_list();
        r.command("app.layout_edit");
        assert!(r.read(|s| s.layout_editing));
        let sidebar_at = |r: &mut Rig| {
            r.ensure_drawn();
            r.cx.debug_bounds("col-row-0").expect("sidebar").left()
        };
        let start = sidebar_at(r);
        r.click("pane-hdr-right-0-0");
        assert_ne!(sidebar_at(r), start, "the sidebar moved");
        r.command("layout.undo");
        assert_eq!(sidebar_at(r), start, "and moved back");
        r.command("app.layout_edit");
        assert!(!r.read(|s| s.layout_editing));
    }),
    case(&["nav.next_pane", "nav.previous_pane"], |r| {
        r.focus_list();
        let view = r.view();
        r.command("nav.previous_pane");
        r.press("down");
        assert_ne!(r.view(), view, "the keyboard moved to the sidebar");
        r.press("up");
        assert_eq!(r.view(), view);
        r.command("nav.next_pane");
        // In the sidebar these two would change the view.
        r.press("home");
        let first = r.primary();
        r.press("down");
        assert_eq!(r.view(), view, "it left the sidebar");
        assert_ne!(r.primary(), first, "for the list");
    }),
    case(&["app.focus_sidebar"], |r| {
        for place in ["list", "pdf", "note"] {
            r.reset();
            match place {
                "list" => r.focus_list(),
                "pdf" => r.focus_pdf(false),
                _ => {
                    r.focus_note();
                }
            }
            r.command("app.focus_sidebar");
            assert_eq!(r.tab(), ActiveTab::Library, "from the {place}");
            let view = r.view();
            r.press("down");
            assert_ne!(
                r.view(),
                view,
                "arrows move in the sidebar, from the {place}"
            );
        }
    }),
    case(&["app.sync_now"], |r| {
        r.focus_list();
        let before = (r.dialog(), r.read(|s| s.toasts.len()), r.tab());
        r.command("app.sync_now");
        // No account is set up: it must say something.
        assert_ne!((r.dialog(), r.read(|s| s.toasts.len()), r.tab()), before);
    }),
    case(&["app.sync_status"], |r| {
        r.focus_list();
        r.command("app.sync_status");
        assert_eq!(r.dialog().as_deref(), Some("SyncStatus"));
    }),
    partly(
        &["app.quit"],
        "ends the program; checked up to the Quit action",
        |r| {
            r.focus_list();
            let keys = r.chords("app.quit");
            assert!(r.reaches::<Quit>(&keys[0]));
        },
    ),
    #[cfg(not(target_os = "macos"))]
    partly(
        &["Hide Zinc", "Minimize the window"],
        "the test window cannot be minimized; checked up to the action",
        |r| {
            r.focus_list();
            assert!(r.reaches::<HideApp>("ctrl-h"));
            assert!(r.reaches::<MinimizeActiveWindow>("ctrl-m"));
        },
    ),
    #[cfg(target_os = "macos")]
    partly(
        &["Hide Zinc / hide the other apps", "Minimize the window"],
        "the test window cannot be hidden; checked up to the action",
        |r| {
            r.focus_list();
            assert!(r.reaches::<HideApp>("cmd-h"));
            assert!(r.reaches::<zn_gpui_app::desktop::HideOtherApps>("alt-cmd-h"));
            assert!(r.reaches::<MinimizeActiveWindow>("cmd-m"));
        },
    ),
];

// -------------------------------------------------------------------------------------- the reader

const READER: &[Case] = &[
    case(
        &[
            "Zoom PDF in / out",
            "Fit PDF to page width",
            "ReaderKey::ZoomIn",
            "ReaderKey::ZoomOut",
            "ReaderKey::FitWidth",
        ],
        |r| {
            r.focus_pdf(false);
            r.main("ctrl-0");
            assert_eq!(r.probe().zoom, "fit width");
            r.main("ctrl-=");
            let larger: f32 = r.probe().zoom.parse().expect("a zoom level");
            r.main("ctrl--");
            r.main("ctrl--");
            let smaller: f32 = r.probe().zoom.parse().expect("a zoom level");
            assert!(smaller < larger, "{smaller} < {larger}");
            r.main("ctrl-0");
            assert_eq!(r.probe().zoom, "fit width");
            // Without the main key, and after a click on the toolbar.
            r.click("reader-fit-toggle");
            r.main("ctrl-0");
            r.press("+");
            assert_ne!(r.probe().zoom, "fit width");
            r.reset();
            r.focus_pdf(true);
            let font = r.probe().zoom;
            r.main("ctrl-=");
            assert_ne!(r.probe().zoom, font, "Reading View text grows");
            r.main("ctrl-0");
        },
    ),
    case(
        &[
            "Scroll the document by most of a screen",
            "ReaderKey::ScrollPages",
            "ReaderKey::FirstRow",
            "ReaderKey::LastRow",
        ],
        |r| {
            for reading in [false, true] {
                r.reset();
                r.focus_pdf(reading);
                r.press("home");
                for (on, back) in [("pagedown", "pageup"), ("space", "shift-space")] {
                    let top = r.probe().scroll.1;
                    r.press(on);
                    let down = r.probe().scroll.1;
                    assert!(
                        down > top + 200.0,
                        "{on} scrolls a screen ({top} to {down}, {reading})"
                    );
                    r.press(back);
                    assert!(
                        r.probe().scroll.1 < down - 200.0,
                        "{back} scrolls back ({reading})"
                    );
                }
                r.press("end");
                let end = r.probe().scroll.1;
                assert!(end > 500.0, "End ({end}, {reading})");
                r.press("home");
                assert!(r.probe().scroll.1 < 5.0, "Home ({reading})");
            }
        },
    ),
    case(&["ReaderKey::ScrollStep", "ReaderKey::StepPage"], |r| {
        r.focus_pdf(false);
        r.main("ctrl-0");
        r.press("home");
        r.press("down");
        let step = r.probe().scroll.1;
        assert!(
            step > 20.0 && step < 200.0,
            "Down scrolls a little ({step})"
        );
        r.press("up");
        assert!(r.probe().scroll.1 < 5.0, "Up");
        // The page fits the width, so Right and Left turn the page.
        r.press("right");
        assert_eq!(r.probe().page, 1, "Right");
        r.press("left");
        assert_eq!(r.probe().page, 0, "Left");
        r.press("alt-down");
        assert_eq!(r.probe().page, 1, "Alt+Down");
        r.press("alt-up");
        assert_eq!(r.probe().page, 0, "Alt+Up");
        // Zoomed in past the width, Right pans instead.
        for _ in 0..5 {
            r.main("ctrl-=");
        }
        let x = r.probe().scroll.0;
        r.press("right");
        assert!(r.probe().scroll.0 > x, "Right pans a wide page");
        assert_eq!(r.probe().page, 0);
        r.main("ctrl-0");
    }),
    case(&["ReaderKey::RotateDoc", "ReaderKey::RotatePage"], |r| {
        r.focus_pdf(false);
        r.main("ctrl-]");
        assert_eq!(r.probe().view_rotation, 90);
        assert!(!r.probe().asks_to_change_file, "the view only");
        r.main("ctrl-[");
        assert_eq!(r.probe().view_rotation, 0);
        for keys in ["ctrl-shift-]", "ctrl-shift-["] {
            r.main(keys);
            assert!(
                r.probe().asks_to_change_file,
                "{keys} asks before changing the file"
            );
            r.press("escape");
            assert!(!r.probe().asks_to_change_file);
        }
    }),
    case(
        &[
            "reader.find",
            "ReaderKey::FindNext",
            "ReaderKey::FindPrevious",
        ],
        |r| {
            r.focus_pdf(false);
            r.command("reader.find");
            assert!(r.probe().find_open);
            r.type_text("the");
            assert_eq!(r.probe().find_text, "the");
            for _ in 0..50 {
                if r.probe().matches > 2 {
                    break;
                }
                r.settle();
            }
            assert!(r.probe().matches > 2, "{:?}", r.probe());
            let next = format!("{MAIN}-g");
            let previous = format!("{MAIN}-shift-g");
            for (on, back) in [
                (next.as_str(), previous.as_str()),
                ("f3", "shift-f3"),
                ("enter", "shift-enter"),
                ("down", "up"),
            ] {
                let start = r.probe().match_index;
                r.press(on);
                assert_ne!(r.probe().match_index, start, "{on}");
                r.press(back);
                assert_eq!(r.probe().match_index, start, "{back}");
            }
            r.press("escape");
            assert!(!r.probe().find_open, "Esc closes Find");
            // With the keyboard back on the page.
            r.main("ctrl-g");
            assert!(r.probe().find_open, "Ctrl+G opens Find again");
        },
    ),
    partly(
        &["ReaderKey::Print"],
        "starts the system's print program",
        |_| {
            assert_eq!(reader_key("p", true, false, false), Some(ReaderKey::Print));
            assert!(print_command(Some("article.pdf"), false).is_some());
        },
    ),
    partly(
        &["ReaderKey::Copy"],
        "fixed and tested by pull request #105, not here",
        |_| {
            assert_eq!(reader_key("c", true, false, false), Some(ReaderKey::Copy));
        },
    ),
    case(&[], |r| {
        // The page-number box.
        r.focus_pdf(false);
        r.press("home");
        r.main("ctrl-alt-g");
        assert_eq!(r.probe().page_box.as_deref(), Some("1"));
        r.type_text("2");
        r.press("enter");
        assert_eq!((r.probe().page, r.probe().page_box), (1, None));
        r.main("ctrl-alt-g");
        r.press("escape");
        assert_eq!(r.probe().page_box, None);
        r.press("home");
        assert_eq!(r.probe().page, 0, "the page has the keyboard again");
        // Back and Forward after a jump.
        let reader = r.reader();
        reader.update(r.cx, |v, cx| v.follow_internal_link_for_test(1, 0.1, cx));
        r.settle();
        r.press("alt-left");
        assert_eq!(r.probe().page, 0, "Alt+Left goes back");
        r.press("alt-right");
        assert_eq!(r.probe().page, 1, "Alt+Right goes forward");
        r.press("home");
    }),
    case(&[], |r| {
        // Zotero's annotation keys, as the user guide lists them.
        r.focus_pdf(false);
        r.press("home");
        for (keys, tool) in [
            ("alt-1", "highlight"),
            ("alt-2", "underline"),
            ("alt-3", "note"),
            ("alt-6", "ink"),
            ("alt-7", "eraser"),
        ] {
            r.press(keys);
            assert_eq!(r.probe().tool, Some(tool), "{keys}");
            r.press(keys);
            assert_eq!(r.probe().tool, None, "{keys} again");
        }
        r.press("alt-1");
        let color = r.probe().color;
        r.press("alt-8");
        assert_ne!(r.probe().color, color, "Alt+8 takes the next colour");
        r.press("2");
        assert_eq!(r.probe().color, "Red", "a digit picks a colour");
        r.press("1");
        r.press("s");
        assert_eq!(r.probe().tool, None, "S selects");

        let before = r.annotations();
        r.select_pdf_text(0);
        assert!(r.probe().selected_text.is_some());
        r.main("ctrl-alt-1");
        assert_eq!(r.annotations(), before + 1, "Ctrl+Alt+1 highlights");
        r.select_pdf_text(3);
        r.main("ctrl-alt-2");
        assert_eq!(r.annotations(), before + 2, "Ctrl+Alt+2 underlines");
        r.press("escape");
        let [(at, _), _] = r.pdf_words(0);
        r.click_at(at);
        assert!(
            r.probe().selected_annotation.is_some(),
            "a click opens its card"
        );
        r.press("delete");
        assert_eq!(r.annotations(), before + 1, "Delete removes it");
        let [(at, _), _] = r.pdf_words(3);
        r.click_at(at);
        r.press("backspace");
        assert_eq!(r.annotations(), before, "Backspace too");
        // Undo works for annotations.
        r.main("ctrl-z");
        assert_eq!(r.annotations(), before + 1, "undo");
        r.main("ctrl-y");
        assert_eq!(r.annotations(), before, "redo");

        r.select_pdf_text(6);
        r.press("escape");
        assert_eq!(r.probe().selected_text, None, "Esc clears the selection");

        r.reset();
        r.focus_pdf(true);
        let color = r.probe().color;
        r.press("alt-4");
        assert_ne!(r.probe().color, color, "Alt+4 in the Reading View");
    }),
    case(
        &[
            "reader.read_aloud",
            "reader.read_aloud_next",
            "reader.read_aloud_previous",
            "reader.read_aloud_next_paragraph",
            "reader.read_aloud_previous_paragraph",
        ],
        |r| {
            r.focus_pdf(false);
            r.press("home");
            r.command("reader.read_aloud");
            for _ in 0..300 {
                if r.read_aloud().is_some_and(|p| p.error.is_some()) {
                    break;
                }
                r.settle();
                std::thread::sleep(Duration::from_millis(5));
            }
            let sentence = |r: &mut Rig| r.read_aloud().expect("the Read Aloud bar").sentence;
            let first = sentence(r);
            r.command("reader.read_aloud_next");
            assert_eq!(sentence(r), first + 1, "next sentence");
            r.command("reader.read_aloud_previous");
            assert_eq!(sentence(r), first, "previous sentence");
            r.command("reader.read_aloud_next_paragraph");
            let paragraph = sentence(r);
            assert!(paragraph > first, "next paragraph");
            r.command("reader.read_aloud_next");
            r.command("reader.read_aloud_previous_paragraph");
            assert_eq!(sentence(r), paragraph, "back to the start of the paragraph");
            r.press("escape");
            assert!(r.read_aloud().is_none(), "Esc closes the bar");
        },
    ),
];

// ------------------------------------------------------------------------- notes and text boxes

/// Type into the box that has the keyboard, then use every editing key on it.
fn edit_keys(r: &mut Rig, name: &str) {
    let untouched = |r: &mut Rig| {
        let reader = matches!(r.tab(), ActiveTab::Reader(_)).then(|| {
            let p = r.probe();
            (p.page, p.zoom, p.tool)
        });
        let flags = r.read(|s| {
            (
                s.left_open,
                s.right_open,
                s.show_menubar,
                s.tabs_switcher_open,
            )
        });
        // The read mark itself: typing in the search box takes the item out of the list.
        let unread = r.read(|s| s.key_is_unread(seed_keys::ITEM_NEJM, "9999-01-01T00:00:00Z"));
        let marks = (unread, r.tags(seed_keys::ITEM_NEJM));
        (r.tab(), r.dialog(), flags, marks, reader)
    };
    r.main("ctrl-a");
    r.press("backspace");
    let before = untouched(r);
    r.type_text("a b/1+-m");
    r.press("home");
    r.type_text("x");
    r.press("end");
    r.type_text("y");
    r.press("left");
    r.type_text("z");
    r.press("up down right");
    assert_eq!(untouched(r), before, "{name}: typing did nothing else");

    let text = "xa b/1+-mzy";
    // What the box holds: select all and copy it. An empty box copies nothing.
    let read = |r: &mut Rig| {
        r.set_clipboard("-");
        r.main("ctrl-a");
        r.main("ctrl-c");
        let copied = r.clipboard().trim_end().to_owned();
        if copied == "-" { String::new() } else { copied }
    };
    assert_eq!(read(r), text, "{name}: typed, selected all and copied");
    r.main("ctrl-x");
    assert_eq!(r.clipboard().trim_end(), text, "{name}: cut");
    assert_eq!(read(r), "", "{name}: cut left the box empty");
    r.set_clipboard(text);
    r.main("ctrl-v");
    assert_eq!(read(r), text, "{name}: paste");
    r.main("ctrl-z");
    assert_eq!(read(r), "", "{name}: undo");
    r.main("ctrl-y");
    assert_eq!(read(r), text, "{name}: redo");
    r.main("ctrl-z");
    r.main("ctrl-shift-z");
    assert_eq!(read(r), text, "{name}: redo with Shift");
}

const TEXT: &[Case] = &[
    case(&["Bold / italic in note editor"], |r| {
        let note = r.focus_note();
        r.type_text("word");
        r.main("ctrl-a");
        r.main("ctrl-b");
        r.main("ctrl-i");
        let saved = r.stored_note(&note);
        assert!(
            saved.contains("<strong>") && saved.contains("<em>"),
            "{saved}"
        );
        assert!(
            r.read(|s| s.left_open),
            "Ctrl+B in a note is bold, not the sidebar"
        );
    }),
    case(&[], |r| {
        r.focus_note();
        edit_keys(r, "note");
    }),
    case(&[], |r| {
        r.click("toolbar-search-box");
        edit_keys(r, "quick search");
    }),
    case(&[], |r| {
        r.click("text-input Filter tags…");
        edit_keys(r, "tag filter");
    }),
    case(&[], |r| {
        r.update(|s, cx| s.open_settings(None, cx));
        r.click("text-input Search settings");
        edit_keys(r, "settings search");
    }),
    case(&[], |r| {
        r.select(seed_keys::ITEM_NEJM);
        // The tags are low in the item pane: a click below the window reaches nothing.
        r.cx.simulate_resize(size(px(1500.), px(2600.)));
        r.settle();
        r.click("text-input Add tag…");
        edit_keys(r, "tag box");
        r.cx.simulate_resize(size(px(1500.), px(1500.)));
        r.settle();
    }),
    case(&[], |r| {
        r.select(seed_keys::ITEM_GPU);
        r.click("ip-header-title");
        edit_keys(r, "item field");
    }),
];

/// The boxes of a document and of dialogs.
const TEXT_DOCUMENT: &[Case] = &[
    case(&[], |r| {
        r.focus_pdf(false);
        r.command("reader.find");
        r.click("text-input Find in document");
        edit_keys(r, "find in PDF");
    }),
    case(&[], |r| {
        r.focus_pdf(false);
        r.click("reader-page-number");
        edit_keys(r, "page number");
    }),
    case(&[], |r| {
        r.focus_pdf(false);
        r.press("home");
        r.select_pdf_text(0);
        r.click("reader-add-comment");
        edit_keys(r, "comment on a highlight");
    }),
    // A dialog puts the keyboard in its box itself.
    case(&[], |r| {
        r.focus_list();
        r.command("library.add_by_identifier");
        edit_keys(r, "add by identifier");
    }),
    case(&[], |r| {
        r.focus_sidebar();
        r.press("f2");
        edit_keys(r, "rename collection");
    }),
];

// ---------------------------------------------------------------- menus and the other hand keys

const OTHER: &[Case] = &[
    case(&[], |r| {
        // The menu key opens the row's menu; arrows move in it and Esc closes it.
        r.focus_list();
        r.press("shift-f10");
        let highlight = |r: &Rig| r.read(|s| s.open_menu.as_ref().and_then(|m| m.highlight));
        let first = highlight(r);
        assert!(first.is_some(), "the menu is open");
        r.press("down");
        assert_ne!(highlight(r), first);
        r.press("escape");
        assert!(r.read(|s| s.open_menu.is_none()));
        let item = r.primary();
        r.press("down");
        assert_ne!(r.primary(), item, "the list has the keyboard again");
        r.focus_sidebar();
        r.press("shift-f10");
        assert!(r.read(|s| s.open_menu.is_some()), "the collection's menu");
    }),
    case(&[], |r| {
        // Zoom keys in an image tab, also after the focus went elsewhere.
        r.update(|s, cx| s.open_attachment_tab(IMAGE, "Figure", seed_keys::ITEM_GPU, cx));
        let zoom = |r: &mut Rig| {
            r.ensure_drawn();
            r.cx.read(|cx| {
                let image = r.app.read(cx).active_image_for_test(cx).expect("image tab");
                image.read(cx).zoom_for_test()
            })
        };
        assert_eq!(zoom(r), None);
        r.main("ctrl-=");
        assert!(zoom(r).is_some());
        r.main("ctrl-0");
        assert_eq!(zoom(r), None);
        r.command("app.shortcut_help");
        r.press("escape");
        r.main("ctrl--");
        assert!(zoom(r).is_some(), "after a dialog took the keyboard");
    }),
];

// ------------------------------------------------------------------------------------------ tests

#[gpui::test]
fn library_shortcuts(cx: &mut TestAppContext) {
    run(LIBRARY, cx);
}

#[gpui::test]
fn tab_and_window_shortcuts(cx: &mut TestAppContext) {
    run(WINDOW, cx);
}

#[gpui::test]
fn reader_shortcuts(cx: &mut TestAppContext) {
    run(READER, cx);
}

#[gpui::test]
fn typing_and_editing_keys_stay_in_text_boxes(cx: &mut TestAppContext) {
    run(TEXT, cx);
}

#[gpui::test]
fn typing_and_editing_keys_stay_in_document_and_dialog_boxes(cx: &mut TestAppContext) {
    run(TEXT_DOCUMENT, cx);
}

#[gpui::test]
fn menus_and_image_keys(cx: &mut TestAppContext) {
    run(OTHER, cx);
}

/// A changed shortcut works with its new keys only, for commands handled in each way: by a GPUI
/// binding, by the list's own key handler and by the reader's.
#[gpui::test]
fn changed_shortcuts_move(cx: &mut TestAppContext) {
    let mut r = rig(cx);
    let ids = ["app.toggle_sidebar", "library.select_all", "reader.find"];
    let old: Vec<String> = ids.iter().map(|id| r.chords(id)[0].clone()).collect();
    for (id, keys) in ids
        .iter()
        .zip(["ctrl-alt-j", "ctrl-shift-u", "ctrl-shift-j"])
    {
        let chord = Chord::parse(keys).unwrap();
        r.update(|s, cx| {
            s.set_shortcut(id, &chord, false, cx).expect("free keys");
        });
    }
    r.focus_list();
    r.press(&old[0]);
    assert!(
        r.read(|s| s.left_open),
        "the old keys no longer hide the sidebar"
    );
    r.command("app.toggle_sidebar");
    assert!(!r.read(|s| s.left_open));
    r.command("app.toggle_sidebar");
    r.press(&old[1]);
    assert_eq!(r.selected().len(), 1, "the old keys no longer select all");
    r.command("library.select_all");
    assert_eq!(r.selected().len(), r.read(|s| s.items.len()));
    r.reset();
    r.focus_pdf(false);
    r.press(&old[2]);
    assert!(!r.probe().find_open, "the old keys no longer open Find");
    r.command("reader.find");
    assert!(r.probe().find_open);
}

#[test]
fn every_shortcut_has_a_case() {
    let covered: HashSet<&str> = [LIBRARY, WINDOW, READER, TEXT, TEXT_DOCUMENT, OTHER]
        .into_iter()
        .flatten()
        .flat_map(|case| case.covers.iter().copied())
        .collect();
    let mut wanted: Vec<String> = COMMANDS.iter().map(|c| c.id.to_owned()).collect();
    wanted.extend(ALL_SHORTCUTS.iter().map(|s| s.label.to_owned()));
    // Every reader key that some key press gives.
    let keys = "a b c d e f g h i j k l m n o p q r s t u v w x y z 0 1 2 3 4 5 6 7 8 9 = - + [ ] _ \
                space pageup pagedown home end up down left right";
    for key in keys.split_whitespace() {
        for bits in 0..8 {
            if let Some(found) = reader_key(key, bits & 1 != 0, bits & 2 != 0, bits & 4 != 0) {
                let name = format!("{found:?}");
                let name = name.split('(').next().unwrap_or_default();
                wanted.push(format!("ReaderKey::{name}"));
            }
        }
    }
    let missing: BTreeSet<&String> = wanted
        .iter()
        .filter(|w| !covered.contains(w.as_str()))
        .collect();
    assert!(missing.is_empty(), "shortcuts with no case: {missing:?}");
}

/// What can be checked for a Mac on any platform: the text people read and what a chord means.
#[test]
fn mac_text_and_meaning_of_the_chords() {
    let registry = zn_ui_state::ShortcutRegistry::new();
    for command in COMMANDS {
        let text = registry.display_for(command.id, true);
        assert!(
            !text.contains("Ctrl") && !text.contains("Alt+"),
            "{}: {text}",
            command.id
        );
        for stored in command.defaults {
            let chord = Chord::parse(stored).expect("default");
            // `Keystroke::parse` wants text that lives as long as the program.
            let cmd: &'static str = stored.replace("ctrl-", "cmd-").leak();
            let pressed = Keystroke::parse(cmd).expect("keystroke");
            assert!(
                chord.matches(&pressed),
                "Cmd means the main key of {stored}"
            );
        }
    }
    for shortcut in ALL_SHORTCUTS {
        let text = platform_keys_for(shortcut.keys, true);
        assert!(!text.contains("Ctrl"), "{}: {text}", shortcut.label);
    }
    assert_eq!(platform_keys_for("Ctrl+Alt+N", true), "Cmd+Option+N");
    assert_eq!(platform_keys_for("Ctrl+Alt+N", false), "Ctrl+Alt+N");
}
