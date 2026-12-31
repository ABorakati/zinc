//! Headless UI tests for Read Aloud.
//!
//! Opens the demo PDF in a real `ReaderView` window with a server voice whose server is not
//! running (so nothing is played), presses the toolbar's Read Aloud button, and checks that the
//! bar opens, the paper is turned into sentences, the voice's failure is shown in plain words,
//! the next-sentence button moves on, and closing the bar keeps the place for next time.
//! Clicking a line with the bar open reads from that line. A 130-page PDF is read from page
//! 126 (past the pages whose words are pulled out when a PDF opens), and going back from
//! there makes page 125, and the voice is given the paragraph rather than one line. Voices are
//! chosen by provider, then language, then voice, and Autoscroll switches off from the bar.
//! Also draws Settings > Read Aloud and switches a provider on.

use std::time::Duration;

use gpui::{
    AppContext as _, Entity, IntoElement, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point, px, size,
};
use zn_ui_reader::{PdfDocumentData, ReadAloudProbe, ReaderView, register_memory_pdf};
use zn_ui_settings::SettingsView;
use zn_ui_state::AppState;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, find_repo_demo_pdf, seed_keys};
use zn_ui_theme::bind_text_input_keys;

const WINDOW_W: f32 = 1200.0;
const WINDOW_H: f32 = 800.0;

/// Nothing listens here, so fetching speech fails at once.
const DEAD_SERVER: &str = "http://127.0.0.1:9/v1";

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    reader: Entity<ReaderView>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_reader_rig(cx: &mut TestAppContext) -> Rig<'_> {
    let pdf = find_repo_demo_pdf()
        .expect("demo-article.pdf must exist in the repository")
        .to_string_lossy()
        .into_owned();
    open_reader_rig_with(cx, pdf)
}

fn open_reader_rig_with(cx: &mut TestAppContext, pdf: String) -> Rig<'_> {
    let fixture = TempLibraryFixture::seeded("read-aloud").expect("seeded fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));

    cx.executor().allow_parking();
    let mut app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    let kokoro = &mut app_state.read_aloud.providers.kokoro;
    kokoro.enabled = true;
    kokoro.address = DEAD_SERVER.to_owned();
    // Listed without asking the server.
    kokoro.voices = "af_heart, af_bella, bf_emma".to_owned();
    app_state.read_aloud.voice = "kokoro:af_heart".to_owned();
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(
            seed_keys::ATT_LANCET_PDF.to_owned(),
            "Full Text PDF".to_owned(),
            Some(pdf),
            st,
            cx,
        )
    });
    // The test window defaults to a pixel density of 2.0 (~4x the page raster); the read-aloud
    // tests only look at logical bounds and reading position, so this rig runs at 1.0.
    vcx.simulate_scale_factor_change(1.0);
    vcx.simulate_resize(size(px(WINDOW_W), px(WINDOW_H)));
    let mut rig = Rig {
        cx: vcx,
        reader,
        state,
        _fixture: fixture,
        _env: env,
    };
    for _ in 0..50 {
        rig.cx.run_until_parked();
        if rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()) {
            break;
        }
        rig.cx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test()),
        "the PDF should finish loading"
    );
    rig.reader.update(rig.cx, |v, cx| v.set_reading_view(false, cx));
    rig.settle();
    rig
}

impl Rig<'_> {
    /// Draw the window itself, so menus drawn on top of the page (as the voice menus are)
    /// are drawn too.
    fn redraw(&mut self) {
        self.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        self.redraw();
    }

    fn click(&mut self, selector: &'static str) {
        let center = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"))
            .center();
        self.cx
            .simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
        self.cx
            .simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
        self.settle();
    }

    fn probe(&self) -> Option<ReadAloudProbe> {
        self.cx
            .read(|cx| self.reader.read(cx).read_aloud_probe_for_test())
    }

    /// Let real time pass (the voice works on its own threads) until `done` holds.
    fn wait_for(&mut self, what: &str, done: impl Fn(&ReadAloudProbe) -> bool) -> ReadAloudProbe {
        for _ in 0..300 {
            self.settle();
            if let Some(p) = self.probe().filter(|p| done(p)) {
                return p;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}: {:?}", self.probe());
    }
}

#[gpui::test]
fn read_aloud_bar_reads_sentences_reports_a_dead_server_and_keeps_the_place(
    cx: &mut TestAppContext,
) {
    let mut rig = open_reader_rig(cx);
    assert!(rig.cx.debug_bounds("reader-read-aloud").is_some());
    assert!(rig.cx.debug_bounds("reader-read-aloud-bar").is_none());
    assert!(rig.probe().is_none());

    // Open the bar: it starts reading at once.
    rig.click("reader-read-aloud");
    assert!(rig.cx.debug_bounds("reader-read-aloud-bar").is_some());
    let first = rig.wait_for("the voice to fail", |p| p.error.is_some());
    assert!(first.ready, "{first:?}");
    assert!(first.sentences > 5, "the demo paper has many sentences: {first:?}");
    assert!(
        first.spoken.as_deref().is_some_and(|s| !s.trim().is_empty()),
        "{first:?}"
    );
    assert!(!first.playing, "a voice that fails stops the reading");
    let error = first.error.clone().unwrap_or_default();
    assert!(error.contains("Could not reach"), "{error}");
    assert_eq!(first.status, error, "the bar shows the problem");

    // Next sentence moves on without playing.
    rig.click("reader-read-aloud-next");
    let next = rig.probe().unwrap_or_default();
    assert_eq!(next.sentence, first.sentence + 1, "{next:?}");
    assert!(!next.playing);
    assert!(next.status.starts_with("Page 1 of "), "{next:?}");

    // Closing keeps the place for next time.
    rig.click("reader-read-aloud-close");
    assert!(rig.probe().is_none());
    assert!(rig.cx.debug_bounds("reader-read-aloud-bar").is_none());
    let resume = rig
        .cx
        .read(|cx| rig.reader.read(cx).read_aloud_resume_for_test());
    assert!(resume.is_some(), "the place is remembered");
}

#[gpui::test]
fn a_passage_asked_for_in_ai_chat_starts_there_and_is_ended_with_the_chat(cx: &mut TestAppContext) {
    let mut rig = open_reader_rig(cx);
    // Somewhere down the first page, to its last word.
    let words = rig.cx.read(|cx| rig.reader.read(cx).page_words_for_test(0).len());
    let start = words / 2;
    let read = |rig: &mut Rig<'_>| {
        rig.reader.update(rig.cx, |v, cx| {
            v.read_passage((0, start as u32), Some((0, words as u32 - 1)), cx)
        });
        rig.settle();
    };
    read(&mut rig);
    let at = rig.wait_for("the voice to fail", |p| p.error.is_some());
    assert!(
        at.start.is_some_and(|(page, word)| page == 0 && word.abs_diff(start) < 60),
        "from the sentence with word {start}: {at:?}"
    );
    rig.reader.update(rig.cx, |v, cx| v.stop_assistant_reading(cx));
    rig.settle();
    assert!(rig.probe().is_none(), "the bar is closed");

    // Once the user has moved it, it is theirs.
    read(&mut rig);
    rig.wait_for("the voice to fail", |p| p.error.is_some());
    rig.click("reader-read-aloud-next");
    rig.reader.update(rig.cx, |v, cx| v.stop_assistant_reading(cx));
    rig.settle();
    assert!(rig.probe().is_some(), "the user's own reading goes on");
}

#[gpui::test]
fn clicking_a_line_with_the_bar_open_reads_from_that_line(cx: &mut TestAppContext) {
    let mut rig = open_reader_rig(cx);
    rig.click("reader-read-aloud");
    let first = rig.wait_for("the voice to fail", |p| p.error.is_some());
    assert_eq!(first.start.map(|s| s.0), Some(0), "{first:?}");

    // A line partway down the first page: reading moves to its first word.
    let words = rig.cx.read(|cx| rig.reader.read(cx).page_words_for_test(0));
    assert!(words.len() > 60, "the demo paper's first page has text");
    let mut pick = words.len() / 2;
    while pick > 0 && words[pick - 1].line == words[pick].line {
        pick -= 1;
    }
    let line = words[pick].line;
    let target = &words[pick + 1.min(words.len() - pick - 1)];
    let at = rig
        .cx
        .read(|cx| {
            rig.reader.read(cx).page_point_for_test(
                0,
                target.x + target.w / 2.0,
                target.y + target.h / 2.0,
            )
        })
        .expect("the first page is drawn");
    rig.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    rig.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    let moved = rig.wait_for("reading to move to the clicked line", |p| {
        p.start != first.start && p.error.is_some()
    });
    let (page, word) = moved.start.unwrap_or_default();
    assert_eq!(page, 0, "{moved:?}");
    assert!(
        word >= pick && words.get(word).is_some_and(|w| w.line == line),
        "reading starts on the clicked line (word {pick}): {moved:?}"
    );
    assert!(moved.spoken.as_deref().is_some_and(|s| !s.is_empty()), "{moved:?}");
    // Clicking selected nothing.
    assert!(rig.cx.debug_bounds("reader-read-aloud-bar").is_some());
}

#[gpui::test]
fn voices_are_chosen_by_provider_then_language_and_autoscroll_can_be_switched_off(
    cx: &mut TestAppContext,
) {
    let mut rig = open_reader_rig(cx);
    rig.click("reader-read-aloud");
    rig.wait_for("the voice to fail", |p| p.error.is_some());
    let voice = |rig: &Rig| rig.cx.read(|cx| rig.state.read(cx).read_aloud.voice.clone());

    // The bar shows the provider, the language and the voice, each its own menu.
    for _ in 0..100 {
        let listed = rig.cx.read(|cx| {
            let catalogue = &rig.state.read(cx).read_aloud_voices;
            catalogue.voices.iter().filter(|v| v.id.starts_with("kokoro:")).count()
        });
        if listed == 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        rig.settle();
    }
    assert!(rig.cx.debug_bounds("reader-read-aloud-provider").is_some());
    assert!(rig.cx.debug_bounds("reader-read-aloud-voice").is_some());

    // Kokoro's languages: English (UK) comes before English (US). Picking it switches to its
    // voice at once.
    rig.click("reader-read-aloud-language");
    assert!(rig.cx.debug_bounds("reader-read-aloud-voice-menu").is_some());
    assert!(rig.cx.debug_bounds("reader-read-aloud-voice-option-1").is_some());
    assert!(rig.cx.debug_bounds("reader-read-aloud-voice-option-2").is_none());
    rig.click("reader-read-aloud-voice-option-0");
    assert_eq!(voice(&rig), "kokoro:bf_emma");
    assert!(
        rig.cx.debug_bounds("reader-read-aloud-voice-menu").is_none(),
        "picking closes the menu"
    );

    // Back to English (US), then the voice menu lists only its two voices, by name.
    rig.click("reader-read-aloud-language");
    rig.click("reader-read-aloud-voice-option-1");
    rig.click("reader-read-aloud-voice");
    assert!(rig.cx.debug_bounds("reader-read-aloud-voice-option-1").is_some());
    assert!(rig.cx.debug_bounds("reader-read-aloud-voice-option-2").is_none());
    rig.click("reader-read-aloud-voice-option-0");
    assert_eq!(voice(&rig), "kokoro:af_bella");

    // Autoscroll is on until switched off on the bar.
    let follow = |rig: &Rig| rig.cx.read(|cx| rig.state.read(cx).read_aloud.follow);
    assert!(follow(&rig));
    rig.click("reader-read-aloud-autoscroll");
    assert!(!follow(&rig));
    rig.click("reader-read-aloud-autoscroll");
    assert!(follow(&rig));
}

/// A PDF of `pages` letter pages, each with two lines of text in Helvetica.
fn text_pdf(pages: usize) -> Vec<u8> {
    let mut bodies: Vec<Vec<u8>> = Vec::new();
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    bodies.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    bodies.push(
        format!("<< /Type /Pages /Kids [ {} ] /Count {pages} >>", kids.join(" ")).into_bytes(),
    );
    bodies.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    for i in 0..pages {
        let n = i + 1;
        let content = format!(
            "BT /F1 12 Tf 72 700 Td (This is page {n}. It is about water.) Tj \
             0 -16 Td (The second line of page {n} ends here.) Tj ET"
        );
        bodies.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            )
            .into_bytes(),
        );
        bodies.push(
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
        );
    }
    let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (k, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", k + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", bodies.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            bodies.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[test]
fn words_of_later_pages_are_pulled_out_when_asked_for() {
    register_memory_pdf("mem://read-aloud-130-a.pdf", text_pdf(130));
    let doc = PdfDocumentData::load(Some("mem://read-aloud-130-a.pdf"), "Long");
    assert_eq!(doc.page_count(), 130);
    assert!(!doc.page_words[0].is_empty(), "the first pages have words when opened");
    assert!(doc.page_words[125].is_empty(), "later pages have none until asked for");
    let got = doc.words_of_pages(&[125, 129, 400]);
    assert_eq!(got.len(), 2, "pages past the end are left out");
    let text: Vec<&str> = got[0].1.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(got[0].0, 125);
    assert!(text.join(" ").starts_with("This is page 126."), "{text:?}");
}

#[gpui::test]
fn a_long_pdf_is_read_from_a_page_past_the_first_hundred_and_twenty(cx: &mut TestAppContext) {
    register_memory_pdf("mem://read-aloud-130-b.pdf", text_pdf(130));
    let mut rig = open_reader_rig_with(cx, "mem://read-aloud-130-b.pdf".to_owned());
    // Page 126.
    rig.reader.update(rig.cx, |v, cx| v.go_to_page(125, cx));
    rig.settle();

    rig.click("reader-read-aloud");
    let first = rig.wait_for("the voice to fail on page 126", |p| p.error.is_some());
    assert_eq!(first.pages.0, 125, "sentences start on the current page: {first:?}");
    assert!(first.pages.1 < 130, "only the next pages are made: {first:?}");
    assert_eq!(first.spoken.as_deref(), Some("This is page 126."), "{first:?}");
    assert_eq!(first.start, Some((125, 0)), "{first:?}");
    // The voice is given the paragraph, not one line, so the sentences flow into each other.
    let piece = first.piece.clone().unwrap_or_default();
    assert!(
        piece.starts_with("This is page 126. It is about water. The second line of page 126"),
        "{first:?}"
    );
    assert!(piece.len() <= 220, "the first piece for an online voice is short: {piece}");

    // The next sentences are there, then back past the start makes page 125.
    rig.click("reader-read-aloud-next");
    let next = rig.probe().unwrap_or_default();
    assert_eq!(next.spoken.as_deref(), Some("It is about water."), "{next:?}");
    assert!(next.status.starts_with("Page 126 of 130"), "{next:?}");
    rig.click("reader-read-aloud-back");
    rig.click("reader-read-aloud-back");
    let back = rig.wait_for("page 125 to be made", |p| p.ready && p.pages.0 == 124);
    assert_eq!(
        back.spoken.as_deref(),
        Some("The second line of page 125 ends here."),
        "{back:?}"
    );
    let words = rig.cx.read(|cx| rig.reader.read(cx).page_words_for_test(125));
    assert!(!words.is_empty(), "page 126's words were pulled out for reading");
}

#[gpui::test]
fn settings_read_aloud_page_switches_a_provider_on(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("settings-read-aloud").expect("seeded library");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| {
        bind_text_input_keys(cx);
        cx.set_global(app_state.build_theme_tokens());
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();

    let st = state.clone();
    let (settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st, cx));
    vcx.simulate_resize(size(px(1024.), px(2400.)));
    state.update(vcx, |s, cx| s.open_settings(Some("read-aloud"), cx));
    let draw = |vcx: &mut VisualTestContext| {
        let v = settings.clone();
        vcx.draw(point(px(0.), px(0.)), size(px(1024.), px(2400.)), move |_, _| {
            v.into_element()
        });
        vcx.run_until_parked();
    };
    draw(vcx);
    // Who provides the voice, then its language (when a voice with a language is available),
    // then the voice. Bare headless CI runners may have no OS TTS binaries installed.
    let has_system_voices = zn_ui_state::read_aloud::Speaker::has_system_voices()
        && zn_ui_state::read_aloud::Speaker::system_voices()
            .iter()
            .any(|v| !v.language.trim().is_empty());
    if has_system_voices {
        for _ in 0..100 {
            if vcx.debug_bounds("settings-read-aloud-language").is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            draw(vcx);
        }
        assert!(vcx.debug_bounds("settings-read-aloud-language").is_some());
    }
    assert!(vcx.debug_bounds("settings-read-aloud-provider").is_some());
    assert!(vcx.debug_bounds("settings-read-aloud-voice").is_some());
    let toggle = vcx
        .debug_bounds("settings-read-aloud-on-kokoro")
        .expect("the Kokoro switch should be drawn");
    assert!(!state.read_with(vcx, |s, _| s.read_aloud.providers.kokoro.enabled));
    vcx.simulate_mouse_down(toggle.center(), MouseButton::Left, Modifiers::default());
    vcx.simulate_mouse_up(toggle.center(), MouseButton::Left, Modifiers::default());
    draw(vcx);
    assert!(state.read_with(vcx, |s, _| s.read_aloud.providers.kokoro.enabled));
    assert!(state.read_with(vcx, |s, _| s.read_aloud_seq > 0));
}
