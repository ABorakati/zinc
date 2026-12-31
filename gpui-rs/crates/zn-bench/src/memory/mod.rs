//! `zinc-bench --memory`: the memory of Zinc while somebody works with it, for one or two versions.
//!
//! The steps are those of "Memory" in `CONTRIBUTING.md`. Zinc runs with a made-up library in a throwaway folder and
//! presses its own keys, as this program tells it ([`zinc`]).

mod library;
pub mod usage;
mod zinc;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{compute_stats, format_markdown_table};
use library::{MADE, Place};
use usage::Usage;
use zinc::Running;

/// How long Zinc rests before its memory is read.
const REST: Duration = Duration::from_secs(10);
/// Papers per round. The first ones are timed, with a pause after each, and the others pass quickly.
const TIMED_PAPERS: usize = 20;
const QUICK_PAPERS: usize = 80;
const PAUSE: Duration = Duration::from_millis(700);
const QUICK_PAUSE: Duration = Duration::from_millis(120);
const PDFS: usize = 10;
/// Page Down presses in an open PDF.
const SCROLLS: usize = 8;
const ROUNDS: usize = 2;
/// Memory grows from the first round to the second if it does by more than this, in megabytes and as a part of it.
const GROWTH: (f64, f64) = (20.0, 0.1);
/// The times are unsure if the longest is this many times the shortest.
const UNSURE: f64 = 1.5;

const POINTS: [&str; 1 + 3 * ROUNDS] = [
    "1. 10 s after the start",
    "2. After 100 papers",
    "3. PDF open, scrolled",
    "4. After 10 PDFs, closed",
    "2. again",
    "3. again",
    "4. again",
];
const TIMES: [&str; 3] =
    ["Start, until the list is there", "Next paper, until its preview is there", "PDF, until its first page is sharp"];

/// What the papers of the library have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pdfs {
    /// Every third paper is a scan.
    #[default]
    Mixed,
    Text,
    Scanned,
}

impl Pdfs {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "mixed" => Ok(Self::Mixed),
            "text" => Ok(Self::Text),
            "scanned" => Ok(Self::Scanned),
            other => bail!("invalid --pdfs value '{other}': use mixed, text or scanned"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Mixed => "mixed",
            Self::Text => "text",
            Self::Scanned => "scanned",
        }
    }
}

/// A Zinc that does what it is told.
trait Zinc {
    /// Waits for the first picture. Returns what Zinc says about itself, and the milliseconds since the start.
    fn ready(&mut self) -> Result<(Value, f64)>;
    /// Sends a command of the scripted mode. An error of Zinc is an error here.
    fn ask(&mut self, command: &str) -> Result<Value>;
    /// Does nothing for a while. An error if Zinc ended or a part of it crashed.
    fn rest(&mut self, time: Duration) -> Result<()>;
    fn memory(&mut self) -> Result<Usage>;
}

/// One start of one version.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Run {
    /// In the order of [`POINTS`].
    memory: Vec<Usage>,
    /// Milliseconds, in the order of [`TIMES`].
    times: Vec<f64>,
    #[serde(skip)]
    about: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct Version {
    version: String,
    optimised: bool,
    graphics: Graphics,
    runs: Vec<Run>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Graphics {
    name: String,
    /// Whether the window is drawn by the processor. `None`: Zinc did not say.
    by_processor: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Report {
    system: String,
    pdfs: String,
    memory_is: String,
    points: Vec<String>,
    times: Vec<String>,
    /// The old and the new version, or only one.
    versions: Vec<Version>,
}

/// Measures `programs` in alternation, and prints a table for a pull request.
pub fn run(programs: &[PathBuf], runs: usize, pdfs: Pdfs, json: Option<&Path>) -> Result<()> {
    for program in programs {
        if !program.is_file() {
            bail!("{} is not a file", program.display());
        }
    }
    eprintln!("Making a library with 300 papers ...");
    let place = Place::new(pdfs)?;
    let mut versions = Vec::new();
    for (which, program) in programs.iter().enumerate() {
        // Says at once if a version cannot be measured. The first start also makes a backup of the library and
        // brings it up to date, which would be a part of the numbers otherwise.
        place.reset(MADE)?;
        let zinc = first_start(program, &place).with_context(|| program.display().to_string())?;
        let about = &zinc.about;
        versions.push(Version {
            version: about["version"].as_str().unwrap_or("own build").to_owned(),
            optimised: about["optimised"].as_bool().unwrap_or(false),
            graphics: Graphics { name: String::new(), by_processor: None },
            runs: Vec::new(),
        });
        drop(zinc);
        place.keep(column(which, programs.len()))?;
    }
    let total = runs * programs.len();
    eprintln!(
        "Starting Zinc {total} times, for 2 to 3 minutes each. Keep the window of Zinc visible, and do not use the computer meanwhile."
    );
    for run in 0..runs {
        for turn in 0..programs.len() {
            // The other one goes first in every second round, so that none always has the warmer computer.
            let which = if run % 2 == 0 { turn } else { programs.len() - 1 - turn };
            eprintln!("Run {} of {total} ({}) ...", run * programs.len() + turn + 1, column(which, programs.len()));
            place.reset(column(which, programs.len()))?;
            let measured = Running::start(&programs[which], &place)
                .and_then(|mut zinc| use_zinc(&mut zinc))
                .with_context(|| {
                    format!("no numbers, because a run failed ({})", programs[which].display())
                })?;
            versions[which].graphics = graphics(&measured.about)?;
            versions[which].runs.push(measured);
        }
    }
    let report = Report {
        system: system(),
        pdfs: pdfs.name().to_owned(),
        memory_is: usage::TOTAL_NAME.to_owned(),
        points: POINTS.map(str::to_owned).to_vec(),
        times: TIMES.map(str::to_owned).to_vec(),
        versions,
    };
    println!("{}", table(&report));
    if let Some(path) = json {
        std::fs::write(path, serde_json::to_string_pretty(&report)?)
            .with_context(|| format!("cannot write {}", path.display()))?;
        eprintln!("Wrote {}", path.display());
    }
    Ok(())
}

fn first_start(program: &Path, place: &Place) -> Result<Running> {
    let mut zinc = Running::start(program, place)?;
    zinc.ready()?;
    zinc.rest(REST)?;
    Ok(zinc)
}

/// The steps of `CONTRIBUTING.md`.
fn use_zinc(zinc: &mut dyn Zinc) -> Result<Run> {
    let (about, start) = zinc.ready()?;
    zinc.rest(REST)?;
    let mut memory = vec![zinc.memory()?];
    let (mut previews, mut pdfs) = (Vec::new(), Vec::new());
    for _ in 0..ROUNDS {
        for _ in 0..TIMED_PAPERS {
            previews.push(timed(zinc, "preview")?);
            zinc.rest(PAUSE)?;
        }
        for _ in 0..QUICK_PAPERS {
            zinc.ask("next")?;
            zinc.rest(QUICK_PAUSE)?;
        }
        zinc.rest(REST)?;
        memory.push(zinc.memory()?);

        pdfs.push(timed(zinc, "open")?);
        zinc.rest(PAUSE)?;
        let mut page = 0;
        for _ in 0..SCROLLS {
            page = zinc.ask("scroll")?["page"].as_u64().unwrap_or(0);
            zinc.rest(QUICK_PAUSE)?;
        }
        if page < 2 {
            bail!("the PDF did not scroll");
        }
        zinc.rest(PAUSE)?;
        memory.push(zinc.memory()?);
        zinc.ask("close")?;

        for _ in 0..PDFS {
            zinc.ask("preview")?;
            zinc.rest(PAUSE)?;
            pdfs.push(timed(zinc, "open")?);
            zinc.rest(PAUSE)?;
            zinc.ask("close")?;
        }
        zinc.rest(REST)?;
        memory.push(zinc.memory()?);
    }
    Ok(Run { memory, times: vec![start, middle(&previews), middle(&pdfs)], about })
}

fn timed(zinc: &mut dyn Zinc, command: &str) -> Result<f64> {
    zinc.ask(command)?["ms"].as_f64().ok_or_else(|| anyhow!("Zinc gave no time for `{command}`"))
}

fn middle(values: &[f64]) -> f64 {
    compute_stats(values).p50_ms
}

fn graphics(about: &Value) -> Result<Graphics> {
    let gpu = &about["gpu"];
    if let Some(name) = gpu["name"].as_str() {
        let driver = gpu["driver"].as_str().unwrap_or_default();
        return Ok(Graphics { name: format!("{name}, driver {driver}"), by_processor: gpu["software"].as_bool() });
    }
    // GPUI does not tell on macOS. There, Metal always draws with the graphics processor.
    #[cfg(target_os = "macos")]
    if let Some(name) = output("system_profiler", &["SPDisplaysDataType"])
        .and_then(|text| Some(text.lines().find_map(|line| line.trim().strip_prefix("Chipset Model: "))?.to_owned()))
    {
        return Ok(Graphics { name: format!("{name}, driver of macOS"), by_processor: Some(false) });
    }
    Ok(Graphics { name: "unknown".to_owned(), by_processor: None })
}

fn output(program: &str, arguments: &[&str]) -> Option<String> {
    let done = std::process::Command::new(program).args(arguments).output().ok()?;
    done.status.success().then(|| String::from_utf8_lossy(&done.stdout).trim().to_owned())
}

fn system() -> String {
    let name = if cfg!(windows) {
        output("cmd", &["/c", "ver"])
    } else if cfg!(target_os = "macos") {
        output("sw_vers", &["-productVersion"]).map(|version| format!("macOS {version}"))
    } else {
        let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let name = release.lines().find_map(|line| line.strip_prefix("PRETTY_NAME=")).unwrap_or("Linux");
        let session = if std::env::var_os("WAYLAND_DISPLAY").is_some() { "Wayland" } else { "X11" };
        Some(format!("{}, {session}", name.trim_matches('"')))
    };
    format!("{}, {}", name.unwrap_or_else(|| std::env::consts::OS.to_owned()), std::env::consts::ARCH)
}

fn column(which: usize, versions: usize) -> &'static str {
    match (which, versions) {
        (_, 1) => "Zinc",
        (0, _) => "Old",
        _ => "New",
    }
}

/// The report as Markdown.
fn table(report: &Report) -> String {
    let versions = &report.versions;
    let name = |which| column(which, versions.len());
    let runs = match versions[0].runs.len() {
        1 => "one run".to_owned(),
        runs => format!("middle of {runs} runs (lowest–highest)"),
    };
    let mut lines = vec![format!("Memory, measured with `zinc-bench --memory`: {runs}, {} PDFs", report.pdfs)];
    lines.push(String::new());
    lines.push(format!("- System: {}", report.system));
    let numbers: Vec<_> =
        versions.iter().enumerate().map(|(which, v)| format!("{} {}", name(which), v.version)).collect();
    lines.push(format!("- Versions: {}", numbers.join(", ")));
    let same_card = versions.iter().all(|v| v.graphics == versions[0].graphics);
    for (which, version) in versions.iter().enumerate() {
        if which == 0 || !same_card {
            let whose = if same_card { String::new() } else { format!(" ({})", name(which)) };
            lines.push(format!("- Graphics{whose}: {}", version.graphics.name));
        }
        match version.graphics.by_processor {
            Some(false) => {}
            Some(true) => lines.push(format!(
                "- ⚠️ **{}: the window was drawn by the processor, not by a graphics card.** Do not compare these \
                 numbers with those of a computer that uses its card.",
                name(which)
            )),
            None => lines.push(format!("- ⚠️ {}: it is not known whether a graphics card drew the window.", name(which))),
        }
        if !version.optimised {
            lines.push(format!("- ⚠️ **{}: not an optimised build.** Its numbers mean nothing.", name(which)));
        }
    }
    lines.push(String::new());

    let anonymous = versions[0].runs[0].memory[0].anonymous.is_some();
    let mut heads = vec!["Memory in MB".to_owned()];
    heads.extend((0..versions.len()).map(|which| format!("{}: {}", name(which), report.memory_is)));
    if versions.len() == 2 {
        heads.push("Change".to_owned());
    }
    if anonymous {
        heads.extend((0..versions.len()).map(|which| format!("{}: Anonymous", name(which))));
    }
    let total = |v: &Version, point: usize| -> Vec<f64> { v.runs.iter().map(|run| run.memory[point].total).collect() };
    let rows: Vec<Vec<String>> = report
        .points
        .iter()
        .enumerate()
        .map(|(point, label)| {
            let mut row = vec![label.clone()];
            row.extend(versions.iter().map(|v| {
                let grown = growth(v, point).map(|by| format!(" ⚠️ grew by {by:.0}")).unwrap_or_default();
                format!("{}{grown}", range(&total(v, point)))
            }));
            row.extend(change(versions, |v| total(v, point)));
            if anonymous {
                row.extend(versions.iter().map(|v| {
                    range(&v.runs.iter().filter_map(|run| run.memory[point].anonymous).collect::<Vec<_>>())
                }));
            }
            row
        })
        .collect();
    lines.push(markdown(&heads, &rows));

    let mut heads = vec!["Time in ms".to_owned()];
    heads.extend((0..versions.len()).map(|which| name(which).to_owned()));
    if versions.len() == 2 {
        heads.push("Change".to_owned());
    }
    let rows: Vec<Vec<String>> = report
        .times
        .iter()
        .enumerate()
        .map(|(time, label)| {
            let of = |v: &Version| -> Vec<f64> { v.runs.iter().map(|run| run.times[time]).collect() };
            let mut row = vec![label.clone()];
            row.extend(versions.iter().map(|v| range(&of(v))));
            row.extend(change(versions, of));
            row
        })
        .collect();
    lines.push(markdown(&heads, &rows));

    let unsure = |time: usize| {
        versions.iter().any(|v| {
            let times: Vec<f64> = v.runs.iter().map(|run| run.times[time]).collect();
            let stats = compute_stats(&times);
            stats.max_ms > stats.min_ms * UNSURE
        })
    };
    if (0..report.times.len()).any(unsure) {
        lines.push(
            "⚠️ The times differ a lot between the runs, probably because the computer was busy. Do not compare them: \
             measure again."
                .to_owned(),
        );
    }
    for (which, version) in versions.iter().enumerate() {
        if (0..report.points.len()).any(|point| growth(version, point).is_some()) {
            lines.push(format!(
                "⚠️ **{}: the memory grew between the first and the second round.** Look for something that is kept \
                 without a limit.",
                name(which)
            ));
        }
    }
    lines.join("\n")
}

/// By how much the end of the second round is higher than the end of the first, if that is more than [`GROWTH`].
/// The other points do not compare: before the first round no PDF was open yet.
fn growth(version: &Version, point: usize) -> Option<f64> {
    let first = point.checked_sub(3).filter(|_| point + 1 == POINTS.len())?;
    let by: Vec<f64> = version.runs.iter().map(|run| run.memory[point].total - run.memory[first].total).collect();
    let before: Vec<f64> = version.runs.iter().map(|run| run.memory[first].total).collect();
    let by = middle(&by);
    (by > GROWTH.0 && by > middle(&before) * GROWTH.1).then_some(by)
}

fn range(values: &[f64]) -> String {
    let stats = compute_stats(values);
    if values.len() == 1 {
        return format!("{:.0}", stats.p50_ms);
    }
    format!("{:.0} ({:.0}–{:.0})", stats.p50_ms, stats.min_ms, stats.max_ms)
}

/// The change from the old version to the new one, if there are two.
fn change(versions: &[Version], of: impl Fn(&Version) -> Vec<f64>) -> Option<String> {
    let [old, new] = versions else { return None };
    let (old, new) = (middle(&of(old)), middle(&of(new)));
    let percent = ((new - old) / old * 100.0).round();
    // No "-0".
    Some(format!("{:+.0}%", percent + 0.0))
}

fn markdown(heads: &[String], rows: &[Vec<String>]) -> String {
    let heads: Vec<&str> = heads.iter().map(String::as_str).collect();
    let right: Vec<bool> = (0..heads.len()).map(|column| column > 0).collect();
    format_markdown_table(&heads, rows, &right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A Zinc that answers as told. `fails` is the command that goes wrong, with the message.
    #[derive(Default)]
    struct Pretend {
        fails: Option<(&'static str, &'static str)>,
        crashes: bool,
        stays_on_page_one: bool,
        asked: Vec<String>,
        read: usize,
    }

    impl Zinc for Pretend {
        fn ready(&mut self) -> Result<(Value, f64)> {
            Ok((json!({ "ready": true }), 500.0))
        }
        fn ask(&mut self, command: &str) -> Result<Value> {
            self.asked.push(command.to_owned());
            match self.fails {
                Some((at, message)) if at == command => bail!("{message}"),
                _ => Ok(json!({ "ms": 40.0, "page": if self.stays_on_page_one { 1 } else { 3 } })),
            }
        }
        fn rest(&mut self, _: Duration) -> Result<()> {
            if self.crashes && self.asked.len() > 150 {
                bail!("Zinc ended unexpectedly");
            }
            Ok(())
        }
        fn memory(&mut self) -> Result<Usage> {
            self.read += 1;
            Ok(Usage { total: 100.0 * self.read as f64, anonymous: None })
        }
    }

    #[test]
    fn the_steps_are_those_of_the_guide() {
        let mut zinc = Pretend::default();
        let run = use_zinc(&mut zinc).unwrap();
        assert_eq!(run.memory.len(), POINTS.len());
        assert_eq!(run.times, [500.0, 40.0, 40.0]);
        let count = |command: &str| zinc.asked.iter().filter(|asked| *asked == command).count();
        assert_eq!(count("next") + count("preview"), 2 * (100 + 10));
        assert_eq!(count("open"), 2 * (1 + 10));
        assert_eq!(count("open"), count("close"));
    }

    #[test]
    fn a_run_that_went_wrong_gives_no_numbers() {
        let error = |mut zinc: Pretend| use_zinc(&mut zinc).unwrap_err().to_string();
        for (command, message) in [
            ("next", "the dialog WhatsNew is open and takes the keys"),
            ("preview", "the paper was not selected"),
            ("open", "the PDF did not open"),
        ] {
            assert_eq!(error(Pretend { fails: Some((command, message)), ..Default::default() }), message);
        }
        assert!(error(Pretend { crashes: true, ..Default::default() }).contains("ended"));
        assert!(error(Pretend { stays_on_page_one: true, ..Default::default() }).contains("did not scroll"));
    }

    fn version(by_processor: Option<bool>, runs: &[[f64; 7]]) -> Version {
        Version {
            version: "1.0.0".to_owned(),
            optimised: true,
            graphics: Graphics { name: "Card, driver 1".to_owned(), by_processor },
            runs: runs
                .iter()
                .map(|memory| Run {
                    memory: memory.map(|total| Usage { total, anonymous: Some(total / 2.0) }).to_vec(),
                    times: vec![700.0, 70.0, 160.0],
                    about: Value::Null,
                })
                .collect(),
        }
    }

    fn report(versions: Vec<Version>) -> Report {
        Report {
            system: "Linux".to_owned(),
            pdfs: "mixed".to_owned(),
            memory_is: "Pss".to_owned(),
            points: POINTS.map(str::to_owned).to_vec(),
            times: TIMES.map(str::to_owned).to_vec(),
            versions,
        }
    }

    #[test]
    fn the_table_has_the_middle_the_range_and_the_change() {
        let old = version(Some(false), &[[400.0; 7], [420.0; 7], [390.0; 7]]);
        let new = version(Some(false), &[[200.0; 7], [210.0; 7], [190.0; 7]]);
        let text = table(&report(vec![old, new]));
        let row = text.lines().find(|line| line.contains("1. 10 s after the start")).unwrap();
        let cells: Vec<&str> = row.split('|').map(str::trim).collect();
        let expected = ["400 (390–420)", "200 (190–210)", "-50%", "200 (195–210)", "100 (95–105)"];
        assert_eq!(cells[2..7], expected);
        assert!(text.contains("Card, driver 1"));
        assert!(!text.contains("⚠️"), "{text}");
    }

    #[test]
    fn one_version_has_no_change() {
        let text = table(&report(vec![version(Some(false), &[[400.0; 7]])]));
        assert!(!text.contains("Change"));
        assert!(text.contains("Zinc: Pss"));
    }

    #[test]
    fn growth_between_the_rounds_is_in_the_table() {
        let grows = version(Some(false), &[[300.0, 300.0, 350.0, 320.0, 310.0, 360.0, 400.0]]);
        let steady = version(Some(false), &[[300.0, 300.0, 350.0, 320.0, 400.0, 450.0, 335.0]]);
        let text = table(&report(vec![steady, grows]));
        assert!(text.lines().any(|line| line.contains("4. again") && line.contains("400 ⚠️ grew by 80")));
        assert_eq!(text.matches("grew by").count(), 1, "{text}");
        assert!(text.contains("**New: the memory grew"));
    }

    #[test]
    fn times_of_a_busy_computer_are_a_warning() {
        let mut old = version(Some(false), &[[1.0; 7]; 3]);
        old.runs[1].times[0] = 1000.0;
        assert!(!table(&report(vec![old])).contains("busy"));
        let mut old = version(Some(false), &[[1.0; 7]; 3]);
        old.runs[1].times[0] = 1100.0;
        assert!(table(&report(vec![old])).contains("busy"));
    }

    #[test]
    fn a_window_drawn_by_the_processor_is_a_warning() {
        assert!(table(&report(vec![version(Some(true), &[[1.0; 7]])])).contains("drawn by the processor"));
        assert!(table(&report(vec![version(None, &[[1.0; 7]])])).contains("not known"));
        let about = json!({ "gpu": { "name": "llvmpipe", "driver": "Mesa 26", "software": true } });
        let expected = Graphics { name: "llvmpipe, driver Mesa 26".to_owned(), by_processor: Some(true) };
        assert_eq!(graphics(&about).unwrap(), expected);
    }
}
