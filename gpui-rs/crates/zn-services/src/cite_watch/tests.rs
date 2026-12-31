use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use zn_base::traits::{SqlBackend as _, SqlValue};
use zn_cite_runtime::CiteRuntime;
use zn_db::db::items::{CreateItemOptions, create_item};
use zn_db::db::rusqlite_backend::RusqliteBackend;

use super::*;
use zn_doc_cite::doc_watch_service::{DocWatchMode, NOTE_QUIET_MS};
use zn_doc_cite::note_write::KEEP_DISPLACED_MS;
use zn_test_fixtures::read_watched_note as read;

const LINK: &str = "[x](https://x.org#zn-cite:442695:v1:smith2020)";
const FRESH_LINK: &str = "[(Smith, 2020)](https://x.org#zn-cite:427161:v1:smith2020)";

/// A library and a vault in a temporary folder, and an engine with a clock of its own.
struct Bench {
    dir: PathBuf,
    vault: PathBuf,
    db: RusqliteBackend,
    engine: CiteWatchEngine,
    now: u64,
}

impl Bench {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-cite-watch-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let vault = dir.join("vault");
        fs::create_dir_all(&vault).unwrap();
        let library = dir.join("library.sqlite");
        let db = RusqliteBackend::open_library(library.to_str().unwrap()).unwrap();
        add_item(&db, "smith2020", "Smith", "Hepatic resection", "2020");
        add_item(&db, "jones2021", "Jones", "Trial design", "2021");
        add_item(&db, "", "Keyless", "Added a moment ago", "2023");
        let engine =
            CiteWatchEngine::new(library, Arc::new(CiteRuntime::new()), dir.join("originals"));
        Self {
            dir,
            vault,
            db,
            engine,
            now: 1_000,
        }
    }

    fn folder(&self) -> CiteFolderConfig {
        CiteFolderConfig {
            path: self.vault.clone(),
            style_id: String::new(),
            paused: false,
            library: None,
        }
    }

    fn config(&self) -> CiteWatchConfig {
        CiteWatchConfig {
            folders: vec![self.folder()],
            default_style: "apa".to_owned(),
            ..CiteWatchConfig::default()
        }
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.vault.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    /// Let `ms` pass, ticking every half second.
    fn wait(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 500;
            self.engine.tick(self.now);
        }
    }

    fn settle(&mut self) {
        self.wait(NOTE_QUIET_MS + 4_500);
    }

    fn problems(&self) -> Vec<String> {
        self.engine.status().folders[0].problems.clone()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn add_item(db: &RusqliteBackend, citekey: &str, last: &str, title: &str, year: &str) {
    let data = json!({
        "itemType": "journalArticle", "title": title, "citationKey": citekey, "date": year,
        "publicationTitle": "The Lancet",
        "creators": [{"creatorType": "author", "firstName": "Jane", "lastName": last}],
    });
    create_item(db, data.as_object().unwrap(), None, CreateItemOptions::default()).unwrap();
}

#[test]
fn a_note_in_a_folder_is_updated_once_it_is_left_alone_and_then_stays_put() {
    let mut bench = Bench::new();
    let note = bench.write("sub/Note.md", &format!("{LINK}\n\n{{{{BIBLIOGRAPHY}}}}\n"));
    bench.engine.configure(bench.config());
    // Obsidian saves every two seconds while the user types.
    for n in 0..5 {
        fs::write(&note, format!("{LINK} {n}\n\n{{{{BIBLIOGRAPHY}}}}\n")).unwrap();
        bench.wait(2_000);
        // The clock of a file ticks only every 16 ms on Windows, and all texts are equally long.
        std::thread::sleep(Duration::from_millis(40));
        assert!(read(&note).starts_with(LINK), "written while typing");
    }
    bench.settle();
    let text = read(&note);
    assert!(text.starts_with(&format!("{FRESH_LINK} 4\n")), "{text}");
    assert!(text.contains("Hepatic resection"), "{text}");

    let written = fs::metadata(&note).unwrap().modified().unwrap();
    bench.settle();
    bench.settle();
    assert_eq!(fs::metadata(&note).unwrap().modified().unwrap(), written);

    fs::write(&note, text.replace(" 4\n", " and [@jones2021]\n")).unwrap();
    bench.settle();
    let text = read(&note);
    assert!(text.contains("[@jones2021]") && text.contains("Trial design"), "{text}");
    assert_eq!(bench.engine.status().folders[0].citing, 1);
}

#[test]
fn hidden_linked_large_and_uncited_files_are_never_written() {
    let mut bench = Bench::new();
    let outside = bench.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("Out.md"), LINK).unwrap();
    let mut kept = vec![
        bench.write(".obsidian/templates.md", LINK),
        bench.write(".trash/Old.md", LINK),
        bench.write(".git/Note.md", LINK),
        bench.write(".Hidden.md", LINK),
        bench.write("data.txt", LINK),
        bench.write("Plain.md", "No citations, [@smith2020] aside.\n"),
        bench.write("Template.md", "{{BIBLIOGRAPHY}}\n"),
        bench.write("Big.md", &format!("{LINK}{}", " ".repeat(4 * 1024 * 1024))),
        outside.join("Out.md"),
    ];
    let latin = bench.write("Latin.md", "");
    fs::write(&latin, [b"caf\xe9 ".as_slice(), LINK.as_bytes()].concat()).unwrap();
    kept.push(latin);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, bench.vault.join("linked")).unwrap();
        std::os::unix::fs::symlink(outside.join("Out.md"), bench.vault.join("Link.md")).unwrap();
    }
    let before: Vec<_> = kept
        .iter()
        .map(|path| (fs::read(path).unwrap(), fs::metadata(path).unwrap().modified().unwrap()))
        .collect();
    let control = bench.write("Control.md", LINK);
    bench.engine.configure(bench.config());
    bench.settle();
    assert_eq!(read(&control), FRESH_LINK);
    for (path, (bytes, modified)) in kept.iter().zip(before) {
        assert_eq!(fs::read(path).unwrap(), bytes, "{}", path.display());
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
    }
    assert_eq!(bench.problems(), ["Latin.md: the file is not saved as UTF-8"]);
}

#[test]
fn windows_line_endings_byte_order_mark_and_permissions_survive() {
    let mut bench = Bench::new();
    let note = bench.write(
        "Crlf.md",
        &format!("\u{feff}One\r\n{LINK}\r\n\r\n<!-- ZINC_BIBLIOGRAPHY -->"),
    );
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&note, fs::Permissions::from_mode(0o640)).unwrap();
        let note = note.clone();
        move || fs::metadata(&note).unwrap().permissions().mode() & 0o777
    };
    bench.engine.configure(bench.config());
    bench.settle();
    let text = read(&note);
    assert!(text.starts_with(&format!("\u{feff}One\r\n{FRESH_LINK}\r\n")), "{text:?}");
    assert!(text.contains("Hepatic resection"), "{text:?}");
    assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
    assert!(!text.ends_with('\n'));
    #[cfg(unix)]
    assert_eq!(mode(), 0o640);
    bench.wait(KEEP_DISPLACED_MS + 500);
    let names: Vec<_> = fs::read_dir(&bench.vault).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(names, ["Crlf.md"], "a temporary file was left behind");
}

#[test]
fn a_save_while_zinc_formats_the_note_is_kept_and_formatted_later() {
    let mut bench = Bench::new();
    let note = bench.write("Note.md", LINK);
    bench.engine.configure(bench.config());
    // The user saves once, after Zinc read the note and before it writes.
    let mut saves = 0;
    bench.engine.before_write = Some(Box::new(move |path| {
        saves += 1;
        if saves == 1 {
            fs::write(path, format!("{LINK} typed meanwhile")).unwrap();
        }
    }));
    while !read(&note).contains("typed") {
        bench.wait(500);
    }
    assert_eq!(read(&note), format!("{LINK} typed meanwhile"));
    bench.wait(NOTE_QUIET_MS - 500);
    assert_eq!(read(&note), format!("{LINK} typed meanwhile"), "written too soon");
    bench.settle();
    assert_eq!(read(&note), format!("{FRESH_LINK} typed meanwhile"));
}

fn original_texts(bench: &Bench) -> Vec<String> {
    let copies = fs::read_dir(bench.dir.join("originals")).into_iter().flatten().flatten();
    let mut texts: Vec<String> = copies
        .filter(|copy| !copy.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|copy| read(&copy.path()))
        .collect();
    texts.sort();
    texts
}

#[test]
fn the_text_from_before_each_change_is_kept_outside_the_vault() {
    let mut bench = Bench::new();
    let note = bench.write("Note.md", LINK);
    bench.write("Plain.md", "nothing to do");
    bench.engine.configure(bench.config());
    bench.settle();
    let second = format!("{LINK} {FRESH_LINK}");
    fs::write(&note, &second).unwrap();
    bench.settle();
    assert_eq!(original_texts(&bench), [LINK.to_owned(), second]);
}

/// A program that appends to a note through a file it keeps open loses none of its lines.
#[test]
fn a_note_that_stays_open_in_another_program_waits_and_is_then_formatted() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut bench = Bench::new();
    let note = bench.write("Log.md", &format!("{LINK} first line\n"));
    // A shell that writes a line when it is told to, and closes the note when it is told again.
    let (shell, script) = if cfg!(windows) {
        ("cmd", ["/C", "(set /p x= & echo second line& set /p y=) >> Log.md"])
    } else {
        ("sh", ["-c", "{ read x; echo 'second line'; read y; } >> Log.md"])
    };
    let mut other = Command::new(shell)
        .args(script)
        .current_dir(&bench.vault)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut tell = other.stdin.take().unwrap();
    let lines = |note: &Path| read(note).lines().map(str::trim_end).collect::<Vec<_>>().join("\n");
    std::thread::sleep(Duration::from_millis(500));
    bench.engine.configure(bench.config());
    bench.settle();
    assert_eq!(lines(&note), format!("{LINK} first line"));
    writeln!(tell).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !read(&note).contains("second") {
        assert!(Instant::now() < deadline, "the shell writes nothing");
        std::thread::sleep(Duration::from_millis(10));
    }
    bench.settle();
    assert_eq!(lines(&note), format!("{LINK} first line\nsecond line"));
    assert!(bench.problems()[0].contains("open"), "{:?}", bench.problems());
    drop(tell);
    other.wait().unwrap();
    bench.settle();
    assert_eq!(lines(&note), format!("{FRESH_LINK} first line\nsecond line"));
    assert!(bench.problems().is_empty());
}

/// More text than Zinc may keep that is in no note: it says so and changes nothing until there is
/// room again.
#[test]
fn zinc_stops_and_says_why_when_it_may_not_delete_what_it_keeps() {
    let mut bench = Bench::new();
    let note = bench.write("Note.md", LINK);
    let kept = bench.dir.join("originals/Note (2026-01-01T00-00-00.000Z 00000000-1 unsaved).md");
    fs::create_dir_all(kept.parent().unwrap()).unwrap();
    fs::File::create(&kept).unwrap().set_len(201 * 1024 * 1024).unwrap();
    bench.engine.configure(bench.config());
    bench.settle();
    assert_eq!(read(&note), LINK);
    let status = bench.engine.status();
    assert!(status.stopped.is_some_and(|why| why.contains("cited copies")));
    assert_eq!((status.notices.len(), status.folders[0].problems.len()), (1, 0));
    fs::remove_file(&kept).unwrap();
    bench.settle();
    assert_eq!(read(&note), FRESH_LINK);
    let status = bench.engine.status();
    assert!(status.notices.is_empty() && status.stopped.is_none());
}

#[test]
fn a_folder_removed_or_paused_during_an_update_is_not_written() {
    let mut bench = Bench::new();
    let notes: Vec<PathBuf> = (0..5).map(|n| bench.write(&format!("{n}.md"), LINK)).collect();
    bench.engine.configure(bench.config());
    // Removed after the notes were read and one of them was about to be written.
    let gate = bench.engine.gate.clone();
    bench.engine.before_write =
        Some(Box::new(move |_| gate.set(&CiteWatchConfig::default())));
    bench.settle();
    assert!(notes.iter().all(|note| read(note) == LINK));
    assert!(original_texts(&bench).is_empty());
    // Watched again, the notes are done.
    bench.engine.before_write = None;
    bench.engine.configure(bench.config());
    bench.settle();
    assert!(notes.iter().all(|note| read(note) == FRESH_LINK));
}

#[test]
fn nothing_is_written_after_a_running_service_was_told_to_stop_watching() {
    let bench = Bench::new();
    let old = std::time::SystemTime::now() - Duration::from_secs(60);
    let notes: Vec<PathBuf> = (0..300)
        .map(|n| {
            let note = bench.write(&format!("{n}.md"), LINK);
            fs::File::options().write(true).open(&note).unwrap().set_modified(old).unwrap();
            note
        })
        .collect();
    let service = CiteWatchService::start(
        bench.dir.join("library.sqlite"),
        Arc::new(CiteRuntime::new()),
        bench.dir.join("watch.lock"),
        bench.dir.join("originals"),
        bench.config(),
    )
    .unwrap();
    let done = || notes.iter().filter(|note| read(note) == FRESH_LINK).count();
    let deadline = Instant::now() + Duration::from_secs(20);
    while done() == 0 {
        assert!(Instant::now() < deadline, "nothing was updated");
    }
    service.configure(CiteWatchConfig::default());
    let at_removal = done();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(done(), at_removal);
    assert!(at_removal < notes.len(), "all notes were done before the folder was removed");
}

/// The thread starts before the service knows whom to tell.
#[test]
fn what_happened_before_somebody_listens_is_not_missed() {
    let bench = Bench::new();
    let service = CiteWatchService::start(
        bench.dir.join("library.sqlite"),
        Arc::new(CiteRuntime::new()),
        bench.dir.join("watch.lock"),
        bench.dir.join("originals"),
        CiteWatchConfig::default(),
    )
    .unwrap();
    let news = Arc::<zn_base::wake_signal::WakeSignal>::default();
    let activity = Arc::<zn_engine_ctl::engine_activity::EngineActivity>::default();
    activity.tell_with(Arc::clone(&news));
    let seen = news.seen();
    service.tell(activity);
    assert_ne!(news.seen(), seen);
}

/// A drive that stops answering holds up the thread for as long as it likes, but not the window.
#[test]
fn removing_and_closing_do_not_wait_for_a_stuck_drive() {
    let bench = Bench::new();
    let note = bench.write("Note.md", LINK);
    let old = std::time::SystemTime::now() - Duration::from_secs(60);
    fs::File::options().write(true).open(&note).unwrap().set_modified(old).unwrap();
    let mut engine = CiteWatchEngine::new(
        bench.dir.join("library.sqlite"),
        Arc::new(CiteRuntime::new()),
        bench.dir.join("originals"),
    );
    let (stuck, is_stuck) = std::sync::mpsc::channel();
    let (answer, answered) = std::sync::mpsc::channel::<()>();
    engine.writer.swap = Box::new(move |_, _| {
        stuck.send(()).ok();
        answered.recv().ok();
        Err(std::io::ErrorKind::TimedOut.into())
    });
    let lock = bench.dir.join("watch.lock");
    let service = CiteWatchService::start_engine(engine, lock, bench.config()).unwrap();
    is_stuck.recv_timeout(Duration::from_secs(10)).expect("the write is stuck");
    let started = Instant::now();
    service.configure(CiteWatchConfig::default());
    assert!(started.elapsed() < Duration::from_secs(5), "remove: {:?}", started.elapsed());
    let started = Instant::now();
    drop(service);
    assert!(started.elapsed() < Duration::from_secs(5), "close: {:?}", started.elapsed());
    drop(answer);
}

/// Two computers with different libraries share one file through a sync service.
#[test]
fn two_computers_do_not_rewrite_a_watched_document_forever() {
    let mut first = Bench::new();
    let mut second = Bench::new();
    second
        .db
        .execute(
            "UPDATE items SET data = replace(data, '\"2020\"', '\"2019\"') WHERE data LIKE ?",
            &[SqlValue::Text("%Hepatic%".to_owned())],
        )
        .unwrap();
    let note = first.write("Paper.md", LINK);
    let config = CiteWatchConfig {
        documents: vec![DocWatchConfig {
            source_path: note.clone(),
            style_id: "apa".to_owned(),
            mode: DocWatchMode::InPlaceWhenUnlocked,
            paused: false,
            while_closed: true,
        }],
        ..CiteWatchConfig::default()
    };
    first.engine.configure(config.clone());
    second.engine.configure(config);
    let mut texts = Vec::new();
    for _ in 0..8 {
        first.settle();
        second.settle();
        texts.push(read(&note));
    }
    assert!(texts[0].contains("2019"), "both computers wrote: {}", texts[0]);
    let written = fs::metadata(&note).unwrap().modified().unwrap();
    first.settle();
    second.settle();
    assert_eq!(fs::metadata(&note).unwrap().modified().unwrap(), written, "{texts:?}");
    let stopped = [&first, &second]
        .iter()
        .any(|bench| bench.engine.status().documents[0].last_error.is_some());
    assert!(stopped, "one of them says why it stopped");
}

#[test]
fn a_program_that_undoes_the_update_is_not_fought() {
    let mut bench = Bench::new();
    let note = bench.write("Note.md", LINK);
    bench.engine.configure(bench.config());
    bench.settle();
    assert_eq!(read(&note), FRESH_LINK);
    fs::write(&note, LINK).unwrap();
    bench.settle();
    assert_eq!(read(&note), LINK);
    assert!(bench.problems()[0].contains("undid"), "{:?}", bench.problems());
    // The next real edit is handled again.
    fs::write(&note, format!("{LINK} more")).unwrap();
    bench.settle();
    assert_eq!(read(&note), format!("{FRESH_LINK} more"));
}

#[test]
fn unknown_keys_are_reported_until_the_library_has_them() {
    let mut bench = Bench::new();
    let note = bench.write("Note.md", &format!("{LINK} [old text](#zn-cite:548101:v1:brown2022)\n"));
    bench.engine.configure(bench.config());
    bench.settle();
    assert_eq!(read(&note), format!("{FRESH_LINK} [old text](#zn-cite:548101:v1:brown2022)\n"));
    assert_eq!(bench.problems(), ["Note.md: line 1: \"brown2022\" is not in your library"]);

    add_item(&bench.db, "brown2022", "Brown", "Later work", "2022");
    bench.settle();
    assert_eq!(read(&note), format!("{FRESH_LINK} [(Brown, 2022)](#zn-cite:166564:v1:brown2022)\n"));
    assert!(bench.problems().is_empty());
}

#[test]
fn a_corrected_item_and_a_new_style_reach_every_citing_note() {
    let mut bench = Bench::new();
    let note = bench.write("Note.md", LINK);
    bench.engine.configure(bench.config());
    bench.settle();
    // The new note loads the changed library before the change has settled.
    bench.write("New.md", LINK);
    bench.wait(3_000);
    bench
        .db
        .execute(
            "UPDATE items SET data = replace(data, '\"2020\"', '\"2019\"') WHERE data LIKE ?",
            &[SqlValue::Text("%Hepatic%".to_owned())],
        )
        .unwrap();
    bench.settle();
    assert!(read(&note).starts_with("[(Smith, 2019)]"), "{}", read(&note));

    let mut config = bench.config();
    config.folders[0].style_id = "ieee".to_owned();
    bench.engine.configure(config);
    bench.settle();
    assert!(read(&note).starts_with("[\\[1\\]]"), "{}", read(&note));
}

#[test]
fn a_folder_of_another_library_is_left_alone() {
    let mut bench = Bench::new();
    let note = bench.write("Note.md", LINK);
    let mut config = bench.config();
    config.folders[0].library = Some(bench.dir.join("other.sqlite"));
    bench.engine.configure(config.clone());
    bench.settle();
    assert_eq!(read(&note), LINK);
    assert!(bench.engine.status().folders[0].error.is_some());
    config.folders[0].library = Some(bench.dir.join("library.sqlite"));
    bench.engine.configure(config);
    bench.settle();
    assert_eq!(read(&note), FRESH_LINK);
}

#[test]
fn a_markdown_document_watched_in_place_keeps_its_pandoc_keys() {
    let mut bench = Bench::new();
    let text = format!("[@jones2021] {LINK}\n\n{{{{BIBLIOGRAPHY}}}}\n");
    let note = bench.write("Paper.md", &text);
    let copy = bench.write("Copied.md", "[@jones2021]\n");
    let document = |source_path: &Path, mode| DocWatchConfig {
        source_path: source_path.to_path_buf(),
        style_id: String::new(),
        mode,
        paused: false,
        while_closed: true,
    };
    bench.engine.configure(CiteWatchConfig {
        documents: vec![
            document(&note, DocWatchMode::InPlaceWhenUnlocked),
            document(&copy, DocWatchMode::LiveCitedCopy),
        ],
        ..bench.config()
    });
    bench.engine.scan_now(&copy);
    bench.settle();
    let updated = read(&note);
    assert!(updated.starts_with(&format!("[@jones2021] {FRESH_LINK}\n")), "{updated}");
    assert!(updated.contains("Trial design") && updated.contains("Hepatic resection"));
    assert_eq!(read(&copy), "[@jones2021]\n");
    assert!(read(&bench.vault.join("Copied (cited).md")).starts_with("(Jones, 2021)\n"));
}

#[test]
fn only_one_service_works_and_the_next_takes_over() {
    let bench = Bench::new();
    let start = || {
        CiteWatchService::start(
            bench.dir.join("library.sqlite"),
            Arc::new(CiteRuntime::new()),
            bench.dir.join("watch.lock"),
            bench.dir.join("originals"),
            bench.config(),
        )
        .unwrap()
    };
    let wait_for_active = |service: &CiteWatchService, active: bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while service.take_status().is_none_or(|status| status.active != active) {
            assert!(Instant::now() < deadline, "active never became {active}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let first = start();
    wait_for_active(&first, true);
    let second = start();
    wait_for_active(&second, false);
    drop(first);
    wait_for_active(&second, true);
}

/// `cargo test -p zn-services --lib vault_of_2000 --release -- --ignored --nocapture`
#[test]
#[ignore = "prints timings"]
fn timings_for_a_vault_of_2000_notes() {
    let mut bench = Bench::new();
    let filler = "Some ordinary prose about surgery and its outcomes. ".repeat(60);
    for n in 0..2_000 {
        let cited = if n % 10 == 0 { LINK } else { "" };
        bench.write(&format!("folder{}/Note {n}.md", n % 40), &format!("{filler}{cited}\n"));
    }
    bench.engine.configure(bench.config());
    let timed = |bench: &mut Bench, what: &str| {
        bench.now += NOTE_QUIET_MS + 2_000;
        let started = Instant::now();
        bench.engine.tick(bench.now);
        println!("{what}: {:?}", started.elapsed());
    };
    timed(&mut bench, "first walk");
    timed(&mut bench, "read 2,000 notes, update 200");
    for _ in 0..5 {
        timed(&mut bench, "idle walk");
    }
    let note = bench.vault.join("folder0/Note 0.md");
    fs::write(&note, format!("{LINK} edited")).unwrap();
    timed(&mut bench, "walk that finds an edit");
    timed(&mut bench, "update it");
    assert_eq!(read(&note), format!("{FRESH_LINK} edited"));
}
