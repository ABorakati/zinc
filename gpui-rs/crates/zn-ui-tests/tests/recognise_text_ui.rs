//! Text recognition for scanned PDFs, through the real reader and Settings windows.
//!
//! A fake recogniser stands in for the operating system and the downloaded models, so nothing is
//! downloaded and no result depends on the computer. The scanned PDFs are made here: each scanned
//! page is one picture with dark bars where print would be.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size,
};
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_reader::{PdfDocumentData, ReaderView};
use zn_ui_settings::SettingsView;
use zn_ui_state::AppState;
use zn_ui_state::backend::text_recognition::{
    CoreError, CoreResult, OcrImageRef, OcrPageResult, OcrWord, Recogniser, RecognitionEngine,
    TextRecognition,
};

const ATTACHMENT: &str = seed_keys::ATT_LANCET_PDF;
const PAGE_W: u32 = 200;
const PAGE_H: u32 = 260;
/// Where the fake recogniser finds its word: `[x, y, w, h]`, shares of the page from its top left.
const FOUND: [f32; 4] = [0.2, 0.4, 0.3, 0.03];
/// Where the stamp of [`Sheet::Stamped`] is printed.
const STAMP: [f32; 4] = [0.1, 0.945, 0.3, 0.025];

#[derive(Clone, Copy, PartialEq)]
enum Sheet {
    /// A picture of a printed page.
    Scan,
    /// The same, turned a quarter by the file.
    TurnedScan,
    /// The same, with a line of real text along the bottom edge.
    Stamped,
    /// Real text, no picture.
    Text,
    /// A picture of empty paper.
    Blank,
}

/// A PDF with one page per entry of `sheets`. Every scanned page shows the same picture object.
fn pdf(sheets: &[Sheet], signed: bool) -> Vec<u8> {
    let picture = |printed: bool| {
        let mut pixels = vec![255u8; (PAGE_W * PAGE_H) as usize];
        if printed {
            for y in (40..PAGE_H - 40).filter(|y| y % 16 < 6) {
                let row = (y * PAGE_W) as usize;
                pixels[row + 30..row + 170].fill(0);
            }
        }
        let mut object = format!(
            "<< /Type /XObject /Subtype /Image /Width {PAGE_W} /Height {PAGE_H} \
             /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
            pixels.len()
        )
        .into_bytes();
        object.extend_from_slice(&pixels);
        object.extend_from_slice(b"\nendstream");
        object
    };
    let stream = |content: String| {
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes()
    };

    let form = if signed {
        " /AcroForm << /Fields [ 6 0 R ] /SigFlags 3 >>"
    } else {
        ""
    };
    let kids: Vec<String> = (0..sheets.len()).map(|i| format!("{} 0 R", 7 + 2 * i)).collect();
    let mut objects: Vec<Vec<u8>> = vec![
        format!("<< /Type /Catalog /Pages 2 0 R{form} >>").into_bytes(),
        format!("<< /Type /Pages /Kids [ {} ] /Count {} >>", kids.join(" "), sheets.len())
            .into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
        picture(true),
        picture(false),
        // Signature checks also scan the raw bytes: only a signed file may name a signature.
        if signed {
            b"<< /FT /Sig /T (Signature) >>".to_vec()
        } else {
            b"<< >>".to_vec()
        },
    ];
    for (i, sheet) in sheets.iter().enumerate() {
        let drawn = |name: &str| format!("q {PAGE_W} 0 0 {PAGE_H} 0 0 cm /{name} Do Q");
        let content = match sheet {
            Sheet::Scan | Sheet::TurnedScan => drawn("Scan"),
            Sheet::Stamped => format!(
                "{} BT /F1 6 Tf 20 8 Td (Downloaded from example.org) Tj ET",
                drawn("Scan")
            ),
            Sheet::Text => (0..12)
                .map(|line| {
                    format!(
                        "BT /F1 8 Tf 20 {} Td (Line {line} of a page that has its own text.) Tj ET ",
                        230 - 16 * line
                    )
                })
                .collect(),
            Sheet::Blank => drawn("Blank"),
        };
        let turned = if *sheet == Sheet::TurnedScan { " /Rotate 90" } else { "" };
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W} {PAGE_H}]{turned} \
                 /Resources << /Font << /F1 3 0 R >> /XObject << /Scan 4 0 R /Blank 5 0 R >> >> \
                 /Contents {} 0 R >>",
                8 + 2 * i
            )
            .into_bytes(),
        );
        objects.push(stream(content));
    }

    let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (k, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", k + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// What the fake computer can do.
#[derive(Default, Clone, Copy)]
struct Computer {
    built_in: bool,
    installed: bool,
    download_fails: bool,
    /// Recognition fails on this call (from 1); 0 never fails.
    fails_at: usize,
}

struct Fake {
    computer: Computer,
    installed: AtomicBool,
    pages_read: Arc<AtomicUsize>,
}

impl RecognitionEngine for Fake {
    fn built_in(&self) -> bool {
        self.computer.built_in
    }

    fn installed(&self) -> bool {
        self.installed.load(Ordering::SeqCst)
    }

    fn download_bytes(&self) -> u64 {
        31_000_000
    }

    fn install(&self) -> CoreResult<()> {
        if self.computer.download_fails {
            return Err(CoreError::Io("no network".into()));
        }
        self.installed.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn remove(&self) -> CoreResult<()> {
        self.installed.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn open(&self) -> CoreResult<Recogniser> {
        let pages_read = Arc::clone(&self.pages_read);
        let fails_at = self.computer.fails_at;
        Ok(Box::new(move |image: OcrImageRef<'_>, _| {
            if pages_read.fetch_add(1, Ordering::SeqCst) + 1 == fails_at {
                return Err(CoreError::InvalidInput("the picture is unreadable".into()));
            }
            let word = |text: &str, [x, y, w, h]: [f32; 4], line| {
                let (iw, ih) = (f64::from(image.width), f64::from(image.height));
                let (left, top) = (f64::from(x) * iw, f64::from(y) * ih);
                let (right, bottom) = (left + f64::from(w) * iw, top + f64::from(h) * ih);
                OcrWord {
                    text: text.to_owned(),
                    pixel_quad: [[left, top], [right, top], [right, bottom], [left, bottom]],
                    norm_rect: [x, y, w, h],
                    confidence: 1.0,
                    line_index: line,
                }
            };
            Ok(OcrPageResult {
                backend_used: "fake".to_owned(),
                width: image.width,
                height: image.height,
                text: "Zanzibar\nDownloaded".to_owned(),
                words: vec![word("Zanzibar", FOUND, 0), word("Downloaded", STAMP, 1)],
                skew_degrees: 0.0,
            })
        }))
    }
}

fn fake(computer: Computer) -> (Arc<Fake>, Arc<AtomicUsize>) {
    let pages_read = Arc::new(AtomicUsize::new(0));
    let fake = Arc::new(Fake {
        installed: AtomicBool::new(computer.installed),
        computer,
        pages_read: Arc::clone(&pages_read),
    });
    (fake, pages_read)
}

const BUILT_IN: Computer = Computer {
    built_in: true,
    installed: false,
    download_fails: false,
    fails_at: 0,
};

fn app_state(cx: &mut TestAppContext, fixture: &TempLibraryFixture, engine: Arc<Fake>) -> Entity<AppState> {
    let mut app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    app_state.text_recognition = TextRecognition::new(engine);
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    cx.update(|cx| cx.new(|_| app_state))
}

struct Rig<'a> {
    cx: &'a mut VisualTestContext,
    reader: Entity<ReaderView>,
    state: Entity<AppState>,
    path: PathBuf,
    pages_read: Arc<AtomicUsize>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_rig(cx: &mut TestAppContext, bytes: Vec<u8>, computer: Computer) -> Rig<'_> {
    open_rig_with(cx, bytes, computer, |_, _| {})
}

/// `prepare` sees the written file and the library before the reader opens them.
fn open_rig_with(
    cx: &mut TestAppContext,
    bytes: Vec<u8>,
    computer: Computer,
    prepare: impl FnOnce(&Path, &mut AppState),
) -> Rig<'_> {
    let fixture = TempLibraryFixture::seeded("recognise-text").expect("seeded fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let path = fixture.attachments_dir.join("scan.pdf");
    std::fs::create_dir_all(&fixture.attachments_dir).unwrap();
    std::fs::write(&path, bytes).unwrap();

    cx.executor().allow_parking();
    let (engine, pages_read) = fake(computer);
    let state = app_state(cx, &fixture, engine);
    state.update(cx, |s, _| prepare(&path, s));
    let st = state.clone();
    let file = path.to_string_lossy().into_owned();
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(ATTACHMENT.to_owned(), "Scan".to_owned(), Some(file), st, cx)
    });
    vcx.simulate_resize(size(px(1200.), px(900.)));
    let mut rig = Rig {
        cx: vcx,
        reader,
        state,
        path,
        pages_read,
        fixture,
        _env: env,
    };
    rig.wait("the PDF is loaded and looked through", |rig| {
        rig.cx.read(|cx| rig.reader.read(cx).is_ready_for_test())
    });
    rig.settle();
    rig
}

impl Rig<'_> {
    fn settle(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(60));
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn wait(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        for _ in 0..100 {
            if done(self) {
                return;
            }
            self.settle();
        }
        panic!("never happened: {what}");
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.cx.debug_bounds(selector).is_some()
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

    fn message(&self) -> Option<String> {
        self.cx.read(|cx| self.reader.read(cx).recognition_for_test(cx).0)
    }

    fn offered(&self) -> Vec<usize> {
        self.cx.read(|cx| self.reader.read(cx).recognition_for_test(cx).1)
    }

    /// Press "Recognise text" on the bar and read what it says before going ahead.
    fn ask(&mut self) -> String {
        self.click("reader-recognise-start");
        self.wait("the bar says what will happen", |rig| {
            rig.message().is_some_and(|m| !m.ends_with("no text."))
        });
        self.message().unwrap()
    }

    /// Go ahead and wait for the run to end.
    fn go(&mut self) {
        self.click("reader-recognise-confirm");
        self.wait("the run ends", |rig| {
            rig.message().is_none_or(|m| m.ends_with("no text."))
        });
    }

    fn toasts(&self) -> String {
        self.cx.read(|cx| {
            self.state
                .read(cx)
                .toasts
                .iter()
                .map(|t| format!("{}: {}\n", t.title, t.description.as_deref().unwrap_or("")))
                .collect()
        })
    }

    fn words(&self, page: usize) -> Vec<String> {
        self.cx.read(|cx| {
            let doc = self.reader.read(cx).document_for_test().expect("a document");
            doc.page_words[page].iter().map(|w| w.text.clone()).collect()
        })
    }

    /// The file on disk, opened afresh.
    fn saved(&self) -> PdfDocumentData {
        PdfDocumentData::from_bytes(std::fs::read(&self.path).unwrap()).expect("the saved PDF opens")
    }

    fn search_text(&self) -> String {
        let db = self.fixture.open_db().unwrap();
        let rows = db
            .query_rows(
                "SELECT content FROM fulltext WHERE attachment_key = ?1",
                &[SqlValue::Text(ATTACHMENT.to_owned())],
            )
            .unwrap();
        rows.first()
            .and_then(|row| row.get_str("content"))
            .unwrap_or_default()
            .to_owned()
    }
}

#[gpui::test]
fn the_bar_counts_only_pages_that_are_pictures_without_text(cx: &mut TestAppContext) {
    let sheets = [Sheet::Text, Sheet::Scan, Sheet::Blank, Sheet::Stamped];
    let mut rig = open_rig(cx, pdf(&sheets, false), BUILT_IN);
    rig.wait("the scanned pages are found", |rig| rig.offered() == [1, 3]);
    rig.settle();
    assert!(rig.shown("reader-recognise-bar"));
    assert_eq!(rig.message().unwrap(), "2 pages have no text.");
}

#[gpui::test]
fn a_pdf_with_text_or_blank_pages_has_no_bar(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Text, Sheet::Blank], false), BUILT_IN);
    for _ in 0..5 {
        rig.settle();
    }
    assert_eq!(rig.message(), None);
    assert!(!rig.shown("reader-recognise-bar"));
}

#[gpui::test]
fn a_closed_bar_stays_closed_and_the_command_stays(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan], false), BUILT_IN);
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.settle();
    rig.click("reader-recognise-dismiss");
    assert_eq!(rig.message(), None);
    assert!(!rig.shown("reader-recognise-bar"));

    // The same document opened again.
    let file = rig.path.to_string_lossy().into_owned();
    let state = rig.state.clone();
    let again = rig
        .cx
        .update(|_, cx| cx.new(|cx| ReaderView::new(ATTACHMENT.to_owned(), "Scan".to_owned(), Some(file), state, cx)));
    for _ in 0..10 {
        rig.settle();
    }
    assert_eq!(rig.cx.read(|cx| again.read(cx).recognition_for_test(cx).0), None);

    rig.reader.update(rig.cx, |v, cx| v.offer_recognition_for_test(cx));
    rig.wait("the menu command asks", |rig| rig.message().is_some());
    assert!(rig.message().unwrap().contains("invisible layer"));
}

#[gpui::test]
fn recognised_text_goes_into_the_file_and_into_search(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Text, Sheet::Scan], false), BUILT_IN);
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.settle();
    let before = std::fs::read(&rig.path).unwrap();

    let asked = rig.ask();
    assert!(asked.starts_with("Zinc adds the text to the PDF file"), "{asked}");
    assert_eq!(std::fs::read(&rig.path).unwrap(), before, "nothing changes before the go-ahead");
    rig.go();

    assert!(rig.toasts().contains("The text is now in the PDF file."), "{}", rig.toasts());
    assert!(rig.words(1).contains(&"Zanzibar".to_owned()));
    assert!(rig.saved().page_words[1].iter().any(|w| w.text == "Zanzibar"));
    assert!(rig.search_text().contains("Zanzibar"));
    assert!(rig.search_text().contains("its own text"));
    assert_eq!(rig.message(), None, "the bar has done its work");
}

#[gpui::test]
fn annotations_and_the_reading_position_stay(cx: &mut TestAppContext) {
    let highlight = serde_json::json!({
        "id": "SCANNED1",
        "type": "highlight",
        "color": "#ff6666",
        "text": "",
        "comment": "Read this again",
        "pageLabel": "1",
        "sortIndex": "00000|000000|00100",
        "position": { "pageIndex": 0, "rects": [[20.0, 100.0, 120.0, 112.0]] },
        "tags": [],
        "dateCreated": "2026-03-01T09:00:00Z",
        "dateModified": "2026-03-01T09:30:00Z"
    });
    let sheets = pdf(&[Sheet::Scan, Sheet::Scan, Sheet::Scan], false);
    let mut rig = open_rig_with(cx, sheets, BUILT_IN, |_, s| {
        s.save_reader_annotations(ATTACHMENT, &[highlight], &[]).unwrap();
    });
    rig.wait("all pages found", |rig| rig.offered().len() == 3);
    let rects = |rig: &Rig<'_>| {
        rig.cx.read(|cx| {
            let found = rig.reader.read(cx).annotations_for_test();
            let mine = found.iter().find(|a| a.id == "SCANNED1").expect("the highlight is there");
            (mine.page_index, mine.comment.clone())
        })
    };
    let before = rects(&rig);
    rig.reader.update(rig.cx, |v, cx| v.go_to_page(2, cx));
    rig.settle();
    rig.ask();
    rig.go();
    assert_eq!(rects(&rig), before);
    assert_eq!(rig.cx.read(|cx| rig.reader.read(cx).current_page_for_test()), 2);
    assert!(rig.words(2).contains(&"Zanzibar".to_owned()));
}

#[gpui::test]
fn a_stamp_is_not_read_a_second_time(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Stamped], false), BUILT_IN);
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.settle();
    rig.ask();
    rig.go();
    let words = rig.words(0);
    assert_eq!(words.iter().filter(|w| w.as_str() == "Downloaded").count(), 1, "{words:?}");
    assert!(words.contains(&"Zanzibar".to_owned()));
}

#[gpui::test]
fn text_lands_where_it_was_seen_on_a_turned_page(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::TurnedScan], false), BUILT_IN);
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.settle();
    rig.ask();
    rig.go();
    let saved = rig.saved();
    assert_eq!(saved.page_dims, vec![(PAGE_H as f32, PAGE_W as f32)]);
    let word = saved.page_words[0]
        .iter()
        .find(|w| w.text == "Zanzibar")
        .expect("the word is in the file");
    assert!((word.x - FOUND[0]).abs() < 0.03 && (word.y - FOUND[1]).abs() < 0.03, "{word:?}");
}

fn assert_kept_for_the_session(rig: &mut Rig<'_>, why: &str) {
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.settle();
    let before = std::fs::read(&rig.path).unwrap();
    let asked = rig.ask();
    assert!(asked.starts_with(why) && asked.contains("leaves the file as it is"), "{asked}");
    rig.go();
    assert_eq!(std::fs::read(&rig.path).unwrap(), before, "the file is untouched");
    assert!(rig.toasts().contains(why), "{}", rig.toasts());
    assert!(rig.words(0).contains(&"Zanzibar".to_owned()), "the session has the text");
    assert!(rig.search_text().contains("Zanzibar"), "search has the text");
}

#[gpui::test]
fn a_signed_pdf_is_never_written(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan], true), BUILT_IN);
    assert_kept_for_the_session(&mut rig, "The PDF is signed");
}

#[gpui::test]
fn a_read_only_file_is_never_written(cx: &mut TestAppContext) {
    let set_read_only = |path: &Path, read_only: bool| {
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false, reason = "a file this test made")]
        permissions.set_readonly(read_only);
        std::fs::set_permissions(path, permissions).unwrap();
    };
    let mut rig = open_rig_with(cx, pdf(&[Sheet::Scan], false), BUILT_IN, |path, _| {
        set_read_only(path, true);
    });
    assert_kept_for_the_session(&mut rig, "The file is read-only");
    // So that the fixture can be removed.
    set_read_only(&rig.path, false);
}

#[gpui::test]
fn a_failed_run_leaves_the_file_as_it_was(cx: &mut TestAppContext) {
    let computer = Computer { fails_at: 2, ..BUILT_IN };
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan, Sheet::Scan, Sheet::Scan], false), computer);
    rig.wait("all pages found", |rig| rig.offered().len() == 3);
    rig.settle();
    let before = std::fs::read(&rig.path).unwrap();
    rig.ask();
    rig.go();
    assert!(rig.toasts().contains("Could not recognise text: Page 2"), "{}", rig.toasts());
    assert_eq!(rig.pages_read.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(&rig.path).unwrap(), before);
    assert_eq!(rig.message().unwrap(), "3 pages have no text.", "it can be tried again");
}

/// Go ahead, then let one task at a time run until the second page is being read.
fn run_to_page_two(rig: &mut Rig<'_>) {
    rig.wait("all pages found", |rig| rig.offered().len() == 3);
    rig.settle();
    rig.ask();
    rig.reader.update(rig.cx, |v, cx| v.confirm_recognition_for_test(cx));
    for _ in 0..1000 {
        if rig.message().is_some_and(|m| m.ends_with("page 2 of 3")) {
            return;
        }
        assert!(rig.cx.executor().tick(), "the run stopped early: {:?}", rig.message());
    }
    panic!("page 2 was never reached: {:?}", rig.message());
}

#[gpui::test]
fn cancel_stops_the_run_and_leaves_the_file(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan, Sheet::Scan, Sheet::Scan], false), BUILT_IN);
    let before = std::fs::read(&rig.path).unwrap();
    run_to_page_two(&mut rig);
    rig.reader.update(rig.cx, |v, cx| v.cancel_recognition_for_test(cx));
    for _ in 0..10 {
        rig.settle();
    }
    assert!(rig.pages_read.load(Ordering::SeqCst) < 3, "the last page is not read");
    assert_eq!(std::fs::read(&rig.path).unwrap(), before);
    assert!(!rig.search_text().contains("Zanzibar"));
    assert_eq!(rig.message().unwrap(), "3 pages have no text.");
}

#[gpui::test]
fn closing_the_reader_during_a_run_is_safe(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan, Sheet::Scan, Sheet::Scan], false), BUILT_IN);
    let before = std::fs::read(&rig.path).unwrap();
    run_to_page_two(&mut rig);
    let Rig {
        cx,
        reader,
        path,
        pages_read,
        fixture,
        _env,
        ..
    } = rig;
    drop(reader);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(pages_read.load(Ordering::SeqCst) < 3, "the last page is not read");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    drop(fixture);
}

#[gpui::test]
fn a_long_scan_is_read_to_its_last_page(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&vec![Sheet::Scan; 300], false), BUILT_IN);
    rig.wait("all pages found", |rig| rig.offered().len() == 300);
    rig.settle();
    rig.ask();
    rig.go();
    assert_eq!(rig.pages_read.load(Ordering::SeqCst), 300);
    // Past the pages whose words a PDF has when it opens.
    assert!(rig.words(299).contains(&"Zanzibar".to_owned()));
}

#[gpui::test]
fn without_its_own_recogniser_the_button_downloads_first(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan], false), Computer::default());
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.settle();
    let asked = rig.ask();
    assert!(asked.contains("downloads it first (31 MB)"), "{asked}");
    assert_eq!(rig.pages_read.load(Ordering::SeqCst), 0);
    rig.go();
    assert!(rig.words(0).contains(&"Zanzibar".to_owned()), "it carried on by itself");
}

#[gpui::test]
fn a_failed_download_changes_nothing(cx: &mut TestAppContext) {
    let computer = Computer { download_fails: true, ..Computer::default() };
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan], false), computer);
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.settle();
    let before = std::fs::read(&rig.path).unwrap();
    rig.ask();
    rig.go();
    assert!(rig.toasts().contains("Download failed"), "{}", rig.toasts());
    assert_eq!(rig.pages_read.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&rig.path).unwrap(), before);
}

#[gpui::test]
fn reading_view_offers_recognition_where_it_has_no_text(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan], false), BUILT_IN);
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.reader.update(rig.cx, |v, cx| v.set_reading_view(true, cx));
    rig.wait("the empty notice offers it", |rig| rig.shown("reading-view-recognise"));
    rig.click("reading-view-recognise");
    rig.wait("it asks first", |rig| {
        rig.message().is_some_and(|m| m.contains("invisible layer"))
    });
}

#[gpui::test]
fn read_aloud_offers_recognition_where_it_has_no_text(cx: &mut TestAppContext) {
    let mut rig = open_rig(cx, pdf(&[Sheet::Scan], false), BUILT_IN);
    rig.wait("the bar", |rig| rig.message().is_some());
    rig.settle();
    rig.click("reader-read-aloud");
    rig.wait("read aloud says there is no text", |rig| {
        rig.shown("reader-read-aloud-recognise")
    });
    rig.click("reader-read-aloud-recognise");
    rig.wait("it asks first", |rig| {
        rig.message().is_some_and(|m| m.contains("invisible layer"))
    });
}

#[gpui::test]
fn settings_downloads_and_removes_the_models(cx: &mut TestAppContext) {
    let fixture = TempLibraryFixture::seeded("recognise-settings").expect("seeded fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    cx.executor().allow_parking();
    let (engine, _) = fake(Computer::default());
    let state = app_state(cx, &fixture, engine);
    let st = state.clone();
    let (_settings, vcx) = cx.add_window_view(move |_, cx| SettingsView::new(st, cx));
    vcx.simulate_resize(size(px(1200.), px(1400.)));
    state.update(vcx, |s, cx| s.open_settings(Some("reader"), cx));
    let mut click = |selector: &'static str| {
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let center = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be drawn"))
            .center();
        vcx.simulate_click(center, Modifiers::default());
        vcx.run_until_parked();
        vcx.read(|cx| state.read(cx).text_recognition.installed())
    };
    assert!(click("settings-recognition-download"));
    assert!(!click("settings-recognition-remove"));
}
