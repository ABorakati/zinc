//! Lets `zinc-bench --memory` use the window the way a person does: move through the papers, open PDFs, scroll.
//!
//! On only when [`SWITCH`] is set at the start, and only for a throwaway library ([`refusal`]). The program that
//! started Zinc writes one command per line to its standard input and gets one line of JSON back for each. A command
//! presses one key of a fixed list, as if it came from the keyboard, and reports what the window shows afterwards. There
//! is no port and no other way in, and no command takes text, opens a file or changes anything.
//!
//! | Command | Key | Answers when |
//! |---|---|---|
//! | `next` | Down | the next paper is selected |
//! | `preview` | Down | the item pane shows the preview of the next paper, with the milliseconds it took |
//! | `open` | Enter | the first page of the PDF is drawn sharply, with the milliseconds it took |
//! | `scroll` | Page Down | at once, with the page in view |
//! | `close` | Ctrl+W, Cmd+W | the library is back |

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Entity, Keystroke, Window};
use serde_json::{Value, json};
use zn_base::wake_signal::WakeSignal;
use zn_ui_state::{ActiveTab, AppState};

use crate::ZincApp;
use crate::link_inbox::LinkInbox;

const SWITCH: &str = "ZN_SCRIPTED";
/// Raised when a command or an answer changes its meaning.
const PROTOCOL: u32 = 1;
/// The library and the settings must be in such a folder, directly in the temporary folder of the system.
const FOLDER_PREFIX: &str = "zinc-bench-";
/// The longest wait for the list at the start, a preview or a PDF.
const LONGEST_WAIT: Duration = Duration::from_secs(30);

/// Whether this start is a scripted one. Ends the program when that is asked for a library that may be a real one.
pub(crate) fn requested(library: Option<&str>) -> bool {
    if std::env::var_os(SWITCH).is_none() {
        return false;
    }
    let folder = |name| std::env::var_os(name).map(PathBuf::from);
    let places = [library.map(PathBuf::from), folder("ZN_CONFIG_DIR"), folder("ZN_DATA_DIR")];
    let why = refusal(&places, &std::env::temp_dir())
        .or_else(|| std::env::var_os("ZN_AUTOMATION").is_none().then(|| "ZN_AUTOMATION must be set too".to_owned()));
    if let Some(why) = why {
        eprintln!("zinc-gpui: {SWITCH} is only for zinc-bench: {why}");
        std::process::exit(2);
    }
    answer(&json!({
        "scripted": PROTOCOL,
        // None for a build of one's own.
        "version": zn_updater::updater::installed_version(),
        "optimised": !cfg!(debug_assertions),
    }));
    true
}

/// Why a scripted start must not use these places. They must exist, in a folder that `zinc-bench` made.
fn refusal(places: &[Option<PathBuf>], temp: &Path) -> Option<String> {
    let Ok(temp) = temp.canonicalize() else {
        return Some("there is no temporary folder".to_owned());
    };
    places.iter().find_map(|place| {
        let Some(place) = place else {
            return Some("the library, ZN_CONFIG_DIR and ZN_DATA_DIR must be given".to_owned());
        };
        // Follows links, so that a link in the temporary folder does not lead to a real library.
        let real = place.canonicalize().ok();
        let throwaway = real.as_deref().and_then(|real| real.strip_prefix(&temp).ok()).is_some_and(|inside| {
            let mut parts = inside.components().map(|part| part.as_os_str().to_string_lossy());
            parts.next().is_some_and(|first| first.starts_with(FOLDER_PREFIX)) && parts.next().is_some()
        });
        (!throwaway).then(|| format!("{} is not in a {FOLDER_PREFIX}… folder in {}", place.display(), temp.display()))
    })
}

fn answer(line: &Value) {
    let mut out = std::io::stdout().lock();
    // Nobody reads any more: the end of the input closes Zinc.
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// Reads and carries out the commands, until the input ends. Then Zinc closes.
pub(crate) fn start(window: AnyWindowHandle, app: Entity<ZincApp>, state: Entity<AppState>, cx: &mut App) {
    let commands = Arc::new(LinkInbox::default());
    let inbox = commands.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            inbox.put([line]);
        }
        inbox.put([String::new()]);
    });
    let script = Script { window, app, state };
    cx.spawn(async move |cx| {
        answer(&script.ready(cx).await.unwrap_or_else(|error| json!({ "error": error })));
        loop {
            for command in commands.take().await {
                let done = match command.trim() {
                    "" => {
                        cx.update(|cx| cx.quit());
                        return;
                    }
                    "next" => script.next(false, cx).await,
                    "preview" => script.next(true, cx).await,
                    "open" => script.open(cx).await,
                    "scroll" => script.scroll(cx),
                    "close" => script.close(cx).await,
                    other => Err(format!("unknown command {other:?}")),
                };
                answer(&done.unwrap_or_else(|error| json!({ "error": error })));
            }
        }
    })
    .detach();
}

struct Script {
    window: AnyWindowHandle,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
}

impl Script {
    /// Waits for the first picture with the list of papers in it. Then the list gets the keys.
    async fn ready(&self, cx: &mut AsyncApp) -> Result<Value, String> {
        let listed = self
            .until(cx, |script, _, cx| {
                let state = script.state.read(cx);
                script.app.read(cx).startup_error().is_some()
                    || (!state.is_loading_list() && state.primary_selected.is_some())
            })
            .await?;
        if let Some(error) = cx.read_entity(&self.app, |app, _| app.startup_error().map(|e| e.reason.clone())) {
            return Err(format!("the library did not open: {error}"));
        }
        if !listed {
            return Err("the list of papers did not appear".to_owned());
        }
        self.next_picture(cx).await?;
        let (gpu, size) = self.in_window(cx, |window, cx| {
            self.app.update(cx, |app, cx| app.focus_list(window, cx));
            (window.gpu_specs(), window.viewport_size())
        })?;
        Ok(json!({
            "ready": true,
            "papers": cx.read_entity(&self.state, |state, _| state.items.len()),
            "window": [f32::from(size.width), f32::from(size.height)],
            "gpu": gpu.map(|gpu| json!({
                "name": gpu.device_name,
                "driver": format!("{} {}", gpu.driver_name, gpu.driver_info).trim(),
                "software": gpu.is_software_emulated,
            })),
        }))
    }

    async fn next(&self, with_preview: bool, cx: &mut AsyncApp) -> Result<Value, String> {
        let selected = |script: &Self, cx: &App| script.state.read(cx).primary_selected.clone();
        let before = cx.update(|cx| selected(self, cx));
        let start = Instant::now();
        self.press("down", cx)?;
        if !self.until(cx, |script, _, cx| selected(script, cx) != before).await? {
            return Err("the paper was not selected".to_owned());
        }
        if with_preview {
            let shown = self
                .until(cx, |script, _, cx| {
                    let Some(paper) = selected(script, cx) else {
                        return false;
                    };
                    script.app.read(cx).item_pane().read(cx).shows_preview_of(&paper, cx)
                })
                .await?;
            if !shown {
                return Err("the preview of the paper did not appear".to_owned());
            }
        }
        Ok(json!({ "ms": milliseconds(start) }))
    }

    async fn open(&self, cx: &mut AsyncApp) -> Result<Value, String> {
        let start = Instant::now();
        self.press("enter", cx)?;
        let drawn = |script: &Self, _: &mut Window, cx: &mut App| {
            script.app.read(cx).active_reader_for_test(cx).is_some_and(|reader| reader.read(cx).shows_page())
        };
        if !self.until(cx, drawn).await? {
            return Err("the PDF did not open".to_owned());
        }
        self.next_picture(cx).await?;
        Ok(json!({ "ms": milliseconds(start) }))
    }

    fn scroll(&self, cx: &mut AsyncApp) -> Result<Value, String> {
        self.press("pagedown", cx)?;
        cx.update(|cx| self.app.read(cx).active_reader_for_test(cx).map(|reader| reader.read(cx).looking_at().0))
            .map(|page| json!({ "page": page }))
            .ok_or_else(|| "no PDF is open".to_owned())
    }

    async fn close(&self, cx: &mut AsyncApp) -> Result<Value, String> {
        self.press(if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" }, cx)?;
        let back = |script: &Self, window: &mut Window, cx: &mut App| {
            let state = script.state.read(cx);
            state.active_tab == ActiveTab::Library
                && state.reader_tabs.is_empty()
                && script.app.read(cx).list_has_focus(window, cx)
        };
        if !self.until(cx, back).await? {
            return Err("the PDF did not close".to_owned());
        }
        // The keys go where the last picture had the focus.
        self.next_picture(cx).await?;
        Ok(json!({}))
    }

    /// The same way in as for a key of the keyboard. A dialog would take the key, so that is an error.
    fn press(&self, key: &'static str, cx: &mut AsyncApp) -> Result<(), String> {
        let key = Keystroke::parse(key).map_err(|error| error.to_string())?;
        self.in_window(cx, |window, cx| {
            if let Some(what) = open_on_top(self.state.read(cx)) {
                return Err(format!("{what} is open and takes the keys"));
            }
            window.dispatch_keystroke(key, cx);
            Ok(())
        })?
    }

    /// Whether `reached` became true in time.
    async fn until(
        &self,
        cx: &mut AsyncApp,
        reached: impl Fn(&Self, &mut Window, &mut App) -> bool,
    ) -> Result<bool, String> {
        let start = Instant::now();
        while !self.in_window(cx, |window, cx| reached(self, window, cx))? {
            if start.elapsed() > LONGEST_WAIT {
                return Ok(false);
            }
            cx.background_executor().timer(Duration::from_millis(1)).await;
        }
        Ok(true)
    }

    fn in_window<T>(&self, cx: &mut AsyncApp, work: impl FnOnce(&mut Window, &mut App) -> T) -> Result<T, String> {
        self.window.update(cx, |_, window, cx| work(window, cx)).map_err(|_| "the window is closed".to_owned())
    }

    /// Returns when the picture after this moment was drawn.
    async fn next_picture(&self, cx: &mut AsyncApp) -> Result<(), String> {
        let drawn = Arc::new(WakeSignal::default());
        let (seen, raise) = (drawn.seen(), drawn.clone());
        self.in_window(cx, |window, _| window.on_next_frame(move |_, _| raise.raise()))?;
        std::future::poll_fn(|cx| drawn.poll_since(seen, cx)).await;
        Ok(())
    }
}

fn milliseconds(since: Instant) -> f64 {
    (since.elapsed().as_secs_f64() * 10_000.0).round() / 10.0
}

/// What is open above the library and gets the keys, for the message.
fn open_on_top(state: &AppState) -> Option<String> {
    if let Some(dialog) = &state.open_dialog {
        let name = format!("{dialog:?}");
        let name = name.split(|c: char| !c.is_alphanumeric()).next().unwrap_or_default();
        return Some(format!("the dialog {name}"));
    }
    let menu = state.open_menu.is_some() || state.notification_tray_open || state.tabs_switcher_open;
    if menu {
        return Some("a menu".to_owned());
    }
    state.pending_group_attachment_confirm.is_some().then(|| "a question".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whatever_takes_the_keys_is_named() {
        let mut state = AppState::open_fast(Some(":memory:".to_owned()), false).unwrap();
        state.open_dialog = None;
        assert_eq!(open_on_top(&state), None);
        state.tabs_switcher_open = true;
        assert_eq!(open_on_top(&state).as_deref(), Some("a menu"));
        state.open_dialog = Some(zn_ui_state::ActiveDialog::WhatsNew);
        assert_eq!(open_on_top(&state).as_deref(), Some("the dialog WhatsNew"));
    }

    #[test]
    fn only_a_folder_that_the_benchmark_made_is_accepted() {
        let temp = std::env::temp_dir().join(format!("zinc-scripted-test-{}", std::process::id()));
        let bench = temp.join("zinc-bench-1");
        let other = temp.join("home");
        for folder in [&bench, &other] {
            std::fs::create_dir_all(folder.join("config")).unwrap();
            std::fs::write(folder.join("library.sqlite"), "").unwrap();
        }
        let ask = |library: Option<PathBuf>, config: Option<PathBuf>| refusal(&[library, config], &temp);
        let library = || Some(bench.join("library.sqlite"));
        let config = || Some(bench.join("config"));

        assert_eq!(ask(library(), config()), None);
        assert!(ask(Some(other.join("library.sqlite")), config()).is_some(), "another folder");
        assert!(ask(library(), Some(other.join("config"))).is_some(), "settings of another folder");
        assert!(ask(None, config()).is_some(), "no library: the usual one would open");
        assert!(ask(library(), None).is_some(), "the usual settings would be used");
        assert!(ask(Some(bench.join("missing.sqlite")), config()).is_some());
        assert!(ask(Some(bench.join("../home/library.sqlite")), config()).is_some(), "a way out");
        assert!(ask(Some(PathBuf::from(":memory:")), config()).is_some());
        #[cfg(unix)]
        {
            let link = bench.join("link.sqlite");
            std::os::unix::fs::symlink(other.join("library.sqlite"), &link).unwrap();
            assert!(ask(Some(link), config()).is_some(), "a link to a real library");
        }
        std::fs::remove_dir_all(&temp).unwrap();
    }
}
