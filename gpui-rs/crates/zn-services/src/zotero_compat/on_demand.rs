//! Starting the citation engine (`--serve --on-demand`) when an app needs it, and moving the
//! ports between the OS, the engine and the desktop app.
//!
//! While no Zinc process runs, the OS listens on the engine's ports: a systemd user socket on
//! Linux, a LaunchAgent with `Sockets` on macOS. The first connection starts the engine, which
//! takes over the open sockets. A Zinc process that was not started this way asks the OS to stop
//! listening before it binds the ports ([`take_over_ports`], [`claim_engine_ports`]) and leaves a
//! small helper behind that makes the OS listen again once the process is gone, however it ended.
//! See `docs/developer-guide/zotero-port-compat.md` for the order of events.

use serde::{Deserialize, Serialize};

#[cfg(all(unix, not(target_os = "macos")))]
pub use native::finds_display;
#[cfg(all(unix, not(target_os = "macos")))]
pub(super) use native::missing_desktop_env;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    EnginePorts, claim_engine_ports, idle_limit, keep_ports_after_exit, listen_again_after_exit,
    engine_settings, manage_registration, registration_files, set_watching_documents,
    sync_registration, sync_registration_once, take_over_ports,
};

/// How the citation engine gets started while Zinc is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineStart {
    #[default]
    Off,
    /// The OS starts it when an app connects to one of its ports.
    OnRequest,
    /// This computer cannot do that, so it starts when the user signs in.
    AtLogin,
}

/// How the engine gets started, as far as this process has set it up.
pub fn engine_start() -> EngineStart {
    #[cfg(not(target_arch = "wasm32"))]
    {
        native::current_start()
    }
    #[cfg(target_arch = "wasm32")]
    {
        EngineStart::Off
    }
}

/// How the engine gets started, or would be, when the setting is on.
pub fn engine_start_when_on() -> EngineStart {
    #[cfg(not(target_arch = "wasm32"))]
    if engine_start() == EngineStart::AtLogin || !native::os_starts_programs_on_request() {
        return EngineStart::AtLogin;
    }
    EngineStart::OnRequest
}

/// Whether Zotero is installed or set up for this user. It uses the same ports as the engine.
/// Checked once per process.
pub fn zotero_on_this_computer() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *FOUND.get_or_init(|| native::zotero_present(&native::zotero_places()))
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, Once, PoisonError};
    use std::time::{Duration, Instant};

    use anyhow::Context;
    use zn_db::files::storage::{DataDirInfo, LocateOptions, NativeFs, locate_zotero_with};

    use super::super::{
        BackgroundServiceMode, PortOwner, ZoteroCompatSettings, apply_start_at_login,
        load_zotero_compat_settings, plist_document, plist_program_arguments, port_owner,
        remove_file_if_exists, request_daemon_handoff, signal_daemon_handoff, stable_exe_path,
        write_file_atomic,
    };
    use super::EngineStart;
    use crate::listen_sockets::{LAUNCHD_SOCKETS, ListenSockets};
    use crate::{DEFAULT_CONNECTOR_PORT, DEFAULT_WORD_PROCESSOR_PORT, configured_api_port};

    const ENGINE_ARGS: [&str; 2] = ["--serve", "--on-demand"];
    const SYSTEMD_SOCKET: &str = "zinc-engine.socket";
    const SYSTEMD_SERVICE: &str = "zinc-engine.service";
    const LAUNCHD_LABEL: &str = "org.zinc.app.engine";
    const LAUNCHD_FILE: &str = "org.zinc.app.engine.plist";

    /// Without activity for this long, an on-demand engine stops.
    const IDLE_LIMIT: Duration = Duration::from_secs(15 * 60);
    /// How long a starting engine waits for a port that a closing Zinc is about to free.
    const CLAIM_WAIT: Duration = Duration::from_secs(3);

    /// `read` ends with a failure when the process holding the other end of the pipe is gone,
    /// for whatever reason; a line means that it no longer wants the OS to listen. The first wait
    /// lets the kernel close its ports, and lets another open Zinc window take them first.
    const RETURN_SCRIPT: &str = r#"read -r _ && exit 0
file=$1; shift
for _ in 1 2 3 4 5 6 7 8 9 10; do
  sleep 0.5
  [ -e "$file" ] || exit 0
  "$@" && exit 0
done"#;

    type Run<'a> = &'a dyn Fn(&str, &[&str]) -> anyhow::Result<()>;

    static MANAGES: AtomicBool = AtomicBool::new(false);
    static WATCHING: AtomicBool = AtomicBool::new(false);
    static CURRENT: Mutex<EngineStart> = Mutex::new(EngineStart::Off);
    static RETURN_HELPER: Mutex<Option<Child>> = Mutex::new(None);

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn current_start() -> EngineStart {
        *lock(&CURRENT)
    }

    /// Time without activity after which an on-demand engine stops: 15 minutes, or
    /// `ZN_ENGINE_IDLE_SECS` for tests.
    pub fn idle_limit() -> Duration {
        std::env::var("ZN_ENGINE_IDLE_SECS")
            .ok()
            .and_then(|secs| secs.trim().parse().ok())
            .map_or(IDLE_LIMIT, Duration::from_secs)
    }

    // ------------------------------------------------------------ registration files

    /// Ports the engine answers on with these settings.
    fn engine_ports(settings: &ZoteroCompatSettings) -> Vec<u16> {
        let mut ports = Vec::with_capacity(3);
        if settings.word_processor_port_enabled {
            ports.push(DEFAULT_WORD_PROCESSOR_PORT);
        }
        if settings.zotero_port_enabled {
            ports.push(DEFAULT_CONNECTOR_PORT);
        }
        ports.push(configured_api_port());
        ports.retain(|port| *port != 0);
        ports
    }

    fn systemd_socket_unit(ports: &[u16]) -> String {
        let listen: String = ports
            .iter()
            .map(|port| format!("ListenStream=127.0.0.1:{port}\n"))
            .collect();
        format!(
            "[Unit]\n\
             Description=Zinc citation engine, started when an app needs it\n\
             \n\
             [Socket]\n\
             {listen}\
             \n\
             [Install]\n\
             WantedBy=sockets.target\n"
        )
    }

    fn systemd_service_unit(exe: &Path) -> anyhow::Result<String> {
        let exe = exe
            .to_str()
            // systemd refuses programs with these characters in their path.
            .filter(|exe| exe.starts_with('/'))
            .filter(|exe| !exe.contains(|c: char| c.is_control() || r#"'"\"#.contains(c)))
            .with_context(|| format!("systemd cannot start {}", exe.display()))?
            .replace('%', "%%");
        let args = ENGINE_ARGS.join(" ");
        // Picker windows started by the engine must outlive it, hence `KillMode=process`.
        Ok(format!(
            "[Unit]\n\
             Description=Zinc citation engine\n\
             \n\
             [Service]\n\
             ExecStart=\"{exe}\" {args}\n\
             KillMode=process\n"
        ))
    }

    fn launchd_plist(exe: &Path, ports: &[u16]) -> String {
        let mut body = plist_program_arguments(exe, &ENGINE_ARGS);
        body.push_str("  <key>AbandonProcessGroup</key>\n  <true/>\n");
        body.push_str(&format!(
            "  <key>Sockets</key>\n  <dict>\n    <key>{LAUNCHD_SOCKETS}</key>\n    <array>\n"
        ));
        for port in ports {
            body.push_str(&format!(
                "      <dict>\n\
                 \x20       <key>SockFamily</key>\n\
                 \x20       <string>IPv4</string>\n\
                 \x20       <key>SockNodeName</key>\n\
                 \x20       <string>127.0.0.1</string>\n\
                 \x20       <key>SockServiceName</key>\n\
                 \x20       <string>{port}</string>\n\
                 \x20     </dict>\n"
            ));
        }
        body.push_str("    </array>\n  </dict>\n");
        plist_document(LAUNCHD_LABEL, &body)
    }

    /// The files that register the engine with this OS, by name: what is written for `exe` when
    /// an app should be able to start it. Empty where the OS has no such feature.
    pub fn registration_files(
        exe: &Path,
        settings: &ZoteroCompatSettings,
    ) -> anyhow::Result<Vec<(&'static str, String)>> {
        let ports = engine_ports(settings);
        if cfg!(target_os = "macos") {
            Ok(vec![(LAUNCHD_FILE, launchd_plist(exe, &ports))])
        } else if cfg!(unix) {
            Ok(vec![
                (SYSTEMD_SOCKET, systemd_socket_unit(&ports)),
                (SYSTEMD_SERVICE, systemd_service_unit(exe)?),
            ])
        } else {
            Ok(Vec::new())
        }
    }

    fn write_if_changed(path: &Path, content: &str) -> anyhow::Result<bool> {
        if std::fs::read(path).is_ok_and(|old| old == content.as_bytes()) {
            return Ok(false);
        }
        write_file_atomic(path, content.as_bytes())?;
        Ok(true)
    }

    /// The link `systemctl enable` makes, which starts the socket at login.
    fn systemd_wants_link(dir: &Path) -> PathBuf {
        dir.join("sockets.target.wants").join(SYSTEMD_SOCKET)
    }

    /// Registers the socket for the next time no Zinc is running. Does not start it: this
    /// process has the ports.
    fn install_systemd(dir: &Path, files: &[(&str, String)], run: Run<'_>) -> anyhow::Result<()> {
        let mut changed = !systemd_wants_link(dir).is_symlink();
        for (name, content) in files {
            changed |= write_if_changed(&dir.join(name), content)?;
        }
        if !changed {
            return Ok(());
        }
        let enabled = run("systemctl", &["--user", "daemon-reload"])
            .and_then(|()| run("systemctl", &["--user", "enable", SYSTEMD_SOCKET]));
        if enabled.is_err() {
            remove_systemd_files(dir)?;
        }
        enabled
    }

    fn remove_systemd_files(dir: &Path) -> anyhow::Result<()> {
        remove_file_if_exists(&systemd_wants_link(dir))?;
        remove_file_if_exists(&dir.join(SYSTEMD_SOCKET))?;
        remove_file_if_exists(&dir.join(SYSTEMD_SERVICE))
    }

    /// Stops the OS from listening and removes the registration. A running engine keeps its
    /// sockets, so it is asked to finish and leave.
    fn remove_systemd(dir: &Path, run: Run<'_>, stop_engine: &dyn Fn()) -> anyhow::Result<()> {
        if !dir.join(SYSTEMD_SOCKET).exists() && !dir.join(SYSTEMD_SERVICE).exists() {
            return Ok(());
        }
        if let Err(err) = run(
            "systemctl",
            &["--user", "disable", "--now", SYSTEMD_SOCKET],
        ) {
            log::warn!("zn-services: {err:#}");
        }
        if run("systemctl", &["--user", "is-active", SYSTEMD_SERVICE]).is_ok() {
            stop_engine();
        }
        remove_systemd_files(dir)?;
        if let Err(err) = run("systemctl", &["--user", "daemon-reload"]) {
            log::warn!("zn-services: {err:#}");
        }
        Ok(())
    }

    // ------------------------------------------------------------ this computer

    /// Runs a short system command, for at most 10 seconds.
    fn run_command(program: &str, args: &[&str]) -> anyhow::Result<()> {
        let mut child = Command::new(program)
            .args(args)
            // Inside an AppImage this points at Zinc's own libraries.
            .env_remove("LD_LIBRARY_PATH")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to run {program}"))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("{program} {} did not finish", args.join(" "));
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        if status.success() {
            return Ok(());
        }
        let mut message = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut message);
        }
        anyhow::bail!(
            "{program} {} failed ({status}): {}",
            args.join(" "),
            message.trim()
        )
    }

    fn registration_dir() -> anyhow::Result<PathBuf> {
        if cfg!(target_os = "macos") {
            super::super::macos_launch_agents_dir()
        } else {
            Ok(super::super::xdg_config_dir()?.join("systemd").join("user"))
        }
    }

    /// Whether this OS can listen for a user's program. On Linux only systemd does.
    pub(super) fn os_starts_programs_on_request() -> bool {
        cfg!(target_os = "macos") || (cfg!(unix) && Path::new("/run/systemd/system").is_dir())
    }

    /// The registration's main file, if the engine is registered.
    fn registered_file() -> Option<PathBuf> {
        if !cfg!(unix) {
            return None;
        }
        let name = if cfg!(target_os = "macos") {
            LAUNCHD_FILE
        } else {
            SYSTEMD_SOCKET
        };
        Some(registration_dir().ok()?.join(name)).filter(|file| file.is_file())
    }

    /// Whether the OS started an engine that is still running.
    fn os_started_engine_runs() -> bool {
        if cfg!(target_os = "macos") {
            Command::new("launchctl")
                .args(["list", LAUNCHD_LABEL])
                .output()
                .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("\"PID\""))
        } else {
            run_command("systemctl", &["--user", "is-active", SYSTEMD_SERVICE]).is_ok()
        }
    }

    /// Makes the OS stop listening on the engine's ports, until [`return_ports_on_exit`]'s
    /// helper runs. An engine it already started keeps running.
    fn release_os_sockets(file: &Path) {
        let released = if cfg!(target_os = "macos") {
            // Unloading the agent also ends its engine, so that one finishes first.
            if os_started_engine_runs() {
                request_daemon_handoff(configured_api_port());
            }
            run_command("launchctl", &["unload", &file.to_string_lossy()])
        } else {
            run_command("systemctl", &["--user", "stop", SYSTEMD_SOCKET])
        };
        if let Err(err) = released {
            log::warn!("zn-services: could not take the ports from the system: {err:#}");
        }
    }

    /// Leaves a helper waiting for this process to end, which then makes the OS listen again.
    fn return_ports_on_exit(file: &Path) {
        let mut helper = lock(&RETURN_HELPER);
        if let Some(child) = helper.as_mut()
            && matches!(child.try_wait(), Ok(None))
        {
            return;
        }
        let file = file.to_string_lossy();
        let listen_again: &[&str] = if cfg!(target_os = "macos") {
            &["launchctl", "load", &file]
        } else {
            &["systemctl", "--user", "start", SYSTEMD_SOCKET]
        };
        match spawn_return_helper(&file, listen_again) {
            Ok(child) => *helper = Some(child),
            Err(err) => log::warn!("zn-services: could not start the port helper: {err}"),
        }
    }

    fn spawn_return_helper(file: &str, listen_again: &[&str]) -> std::io::Result<Child> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", RETURN_SCRIPT, "sh", file])
            .args(listen_again)
            .env_remove("LD_LIBRARY_PATH")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Its own group: Ctrl+C in a terminal ends Zinc, not the helper.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        cmd.spawn()
    }

    fn dismiss_return_helper(mut child: Child) {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = std::io::Write::write_all(&mut stdin, b"stay\n");
        }
        let _ = child.wait();
    }

    /// For an engine the OS started, as it leaves. The OS normally listens all along, but not if
    /// another Zinc process stopped it, found this engine and gave way.
    pub fn listen_again_after_exit() {
        if let Some(file) = registered_file() {
            return_ports_on_exit(&file);
        }
    }

    /// Calls off the helper: another Zinc process takes the ports next, or the engine is no
    /// longer registered.
    pub fn keep_ports_after_exit() {
        if let Some(child) = lock(&RETURN_HELPER).take() {
            dismiss_return_helper(child);
        }
    }

    /// Settings a window needs to find the desktop, for an engine that was started without them:
    /// systemd starts it with what the desktop had told it by then, which early in a session, or
    /// with some window managers, does not include the display.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub(in super::super) fn missing_desktop_env() -> Vec<(String, String)> {
        let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        if DISPLAY_VARS.iter().any(|name| set(name)) {
            return Vec::new();
        }
        let told = Command::new("systemctl")
            .args(["--user", "show-environment"])
            .env_remove("LD_LIBRARY_PATH")
            .output()
            .map(|out| desktop_vars(&String::from_utf8_lossy(&out.stdout)))
            .unwrap_or_default();
        if told
            .iter()
            .any(|(name, _)| DISPLAY_VARS.contains(&name.as_str()))
        {
            return told;
        }
        std::env::var_os("XDG_RUNTIME_DIR")
            .and_then(|dir| find_display(Path::new(&dir), Path::new("/tmp/.X11-unix")))
            .into_iter()
            .collect()
    }

    /// Whether a window started by this process gets a display it was itself not told about.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub fn finds_display() -> bool {
        missing_desktop_env()
            .iter()
            .any(|(name, _)| DISPLAY_VARS.contains(&name.as_str()))
    }

    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    const DISPLAY_VARS: [&str; 2] = ["WAYLAND_DISPLAY", "DISPLAY"];

    /// The desktop's settings in the output of `systemctl --user show-environment`.
    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    fn desktop_vars(environment: &str) -> Vec<(String, String)> {
        environment
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(name, value)| {
                (DISPLAY_VARS.contains(name)
                    || matches!(*name, "XAUTHORITY" | "XDG_CURRENT_DESKTOP" | "XDG_SESSION_TYPE"))
                    && !value.is_empty()
                    // Values with special characters are quoted as `$'...'`.
                    && !value.starts_with('$')
            })
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    /// The Wayland or else X11 display that has a socket on this computer.
    #[cfg(any(all(unix, not(target_os = "macos")), test))]
    fn find_display(runtime_dir: &Path, x11_dir: &Path) -> Option<(String, String)> {
        let first = |dir: &Path, prefix: &str| {
            std::fs::read_dir(dir)
                .ok()?
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .filter(|name| {
                    name.strip_prefix(prefix).is_some_and(|number| {
                        !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
                    })
                })
                .min()
        };
        first(runtime_dir, "wayland-")
            .map(|name| ("WAYLAND_DISPLAY".to_owned(), name))
            .or_else(|| {
                let name = first(x11_dir, "X")?;
                Some(("DISPLAY".to_owned(), format!(":{}", &name[1..])))
            })
    }

    // ------------------------------------------------------------ who has the ports

    fn bind_free(ports: &[u16], sockets: &mut ListenSockets) {
        for port in ports {
            if !sockets.has(*port)
                && let Ok(socket) = std::net::TcpListener::bind(("127.0.0.1", *port))
            {
                sockets.push(socket);
            }
        }
    }

    /// For the desktop app at startup: takes the ports from the OS and from a running engine,
    /// and binds them at once so that clients wait for the app's servers instead of failing.
    pub fn take_over_ports(settings: &ZoteroCompatSettings) {
        let registered = registered_file();
        // The OS first: otherwise the next connection starts another engine while this one
        // leaves.
        if let Some(file) = &registered {
            release_os_sockets(file);
        }
        request_daemon_handoff(configured_api_port());
        let ports = engine_ports(settings);
        let mut sockets = ListenSockets::default();
        bind_free(&ports, &mut sockets);
        if let Some(file) = &registered {
            if ports.iter().any(|port| !sockets.has(*port)) {
                // The helper of a Zinc that just closed can make the OS listen in between.
                release_os_sockets(file);
                bind_free(&ports, &mut sockets);
            }
            return_ports_on_exit(file);
        }
        sockets.offer();
    }

    /// Outcome of [`claim_engine_ports`].
    #[derive(Debug)]
    pub enum EnginePorts {
        /// Bound for this engine. Ports held by other programs are missing.
        Claimed(ListenSockets),
        /// Another Zinc process answers on them.
        Taken,
    }

    /// For an engine the OS did not start: binds the ports, unless another engine or the desktop
    /// app has them. Zinc's own port decides, so that of two engines starting together one wins.
    pub fn claim_engine_ports(settings: &ZoteroCompatSettings) -> EnginePorts {
        let registered = registered_file();
        if let Some(file) = &registered {
            if os_started_engine_runs() {
                return EnginePorts::Taken;
            }
            release_os_sockets(file);
        }
        let Some(sockets) = claim(configured_api_port(), &engine_ports(settings), CLAIM_WAIT)
        else {
            return EnginePorts::Taken;
        };
        if let Some(file) = &registered {
            return_ports_on_exit(file);
        }
        EnginePorts::Claimed(sockets)
    }

    fn claim(api_port: u16, ports: &[u16], wait: Duration) -> Option<ListenSockets> {
        let mut sockets = ListenSockets::default();
        let started = Instant::now();
        while api_port != 0 {
            bind_free(&[api_port], &mut sockets);
            if sockets.has(api_port) {
                break;
            }
            match port_owner(api_port) {
                // It finishes a transaction first, which can take minutes.
                Some(PortOwner::Engine { leaving: true }) => {}
                Some(PortOwner::Engine { leaving: false } | PortOwner::App) => return None,
                None if started.elapsed() >= wait => break,
                None => {}
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        bind_free(ports, &mut sockets);
        Some(sockets)
    }

    // ------------------------------------------------------------ the setting

    /// Lets this process change the registration: only the desktop app does. Pickers, demos,
    /// automated runs and tests leave the user's session alone.
    pub fn manage_registration() {
        MANAGES.store(true, Ordering::SeqCst);
    }

    /// [`sync_registration`] at startup, once per process and in the background.
    pub fn sync_registration_once(watching: impl FnOnce() -> bool) {
        static ONCE: Once = Once::new();
        if !MANAGES.load(Ordering::SeqCst) {
            return;
        }
        ONCE.call_once(|| {
            set_watching_documents(watching());
            let spawned = std::thread::Builder::new()
                .name("zn-engine-registration".into())
                .spawn(|| {
                    // A development build does not put itself in place of the installed Zinc.
                    let synced = if cfg!(debug_assertions) {
                        if let Some(file) = registered_file() {
                            *lock(&CURRENT) = EngineStart::OnRequest;
                            return_ports_on_exit(&file);
                        }
                        return;
                    } else {
                        sync_registration()
                    };
                    if let Err(err) = synced {
                        log::warn!("zn-services: could not register the citation engine: {err:#}");
                    }
                });
            if let Err(err) = spawned {
                log::warn!("zn-services: could not register the citation engine: {err}");
            }
        });
    }

    /// Makes the OS registrations match the saved settings: starting the engine on request, and
    /// starting Zinc's background service at login.
    pub fn sync_registration() -> anyhow::Result<EngineStart> {
        static SYNC: Mutex<()> = Mutex::new(());
        let _one_at_a_time = lock(&SYNC);
        // Read under the lock, so that the last change wins.
        let settings = load_zotero_compat_settings();
        let start = if MANAGES.load(Ordering::SeqCst) {
            register(&settings)?
        } else {
            EngineStart::Off
        };
        let watching = MANAGES.load(Ordering::SeqCst) && WATCHING.load(Ordering::SeqCst);
        let (at_login, mode) = at_login(&settings, start, watching);
        *lock(&CURRENT) = start;
        apply_start_at_login(at_login, mode)?;
        Ok(start)
    }

    /// Whether Zinc starts when the user signs in, and as what. The user's own setting comes
    /// first; without it the engine starts there when nothing else would start it: no app asks
    /// for a document to be watched.
    fn at_login(
        settings: &ZoteroCompatSettings,
        start: EngineStart,
        watching: bool,
    ) -> (bool, BackgroundServiceMode) {
        if settings.start_at_login {
            (true, settings.background_mode)
        } else {
            (
                watching || start == EngineStart::AtLogin,
                BackgroundServiceMode::HeadlessDaemon,
            )
        }
    }

    /// Notes whether documents or note folders are watched. `true` when that changed and
    /// [`sync_registration`] has to follow.
    pub fn set_watching_documents(watching: bool) -> bool {
        WATCHING.swap(watching, Ordering::SeqCst) != watching && MANAGES.load(Ordering::SeqCst)
    }

    /// `settings` for an engine. One that only runs because documents are watched, without the
    /// user having asked for Zinc in the background, leaves Zotero's ports to Zotero.
    pub fn engine_settings(
        mut settings: ZoteroCompatSettings,
        watching: bool,
    ) -> ZoteroCompatSettings {
        if watching
            && !settings.start_at_login
            && settings.background_mode == BackgroundServiceMode::Off
            && !settings.engine_on_demand_enabled()
        {
            settings.zotero_port_enabled = false;
            settings.word_processor_port_enabled = false;
        }
        settings
    }

    fn register(settings: &ZoteroCompatSettings) -> anyhow::Result<EngineStart> {
        if !cfg!(unix) {
            return Ok(if settings.engine_on_demand_enabled() {
                EngineStart::AtLogin
            } else {
                EngineStart::Off
            });
        }
        let dir = registration_dir()?;
        if !settings.engine_on_demand_enabled() {
            keep_ports_after_exit();
            if cfg!(target_os = "macos") {
                if let Some(file) = registered_file() {
                    release_os_sockets(&file);
                    remove_file_if_exists(&file)?;
                }
            } else {
                remove_systemd(&dir, &run_command, &|| {
                    signal_daemon_handoff(configured_api_port());
                })?;
            }
            return Ok(EngineStart::Off);
        }
        let files = registration_files(&stable_exe_path()?, settings);
        if cfg!(target_os = "macos") {
            for (name, content) in files? {
                write_if_changed(&dir.join(name), &content)?;
            }
        } else if let Err(err) =
            files.and_then(|files| install_systemd(&dir, &files, &run_command))
        {
            log::warn!("zn-services: cannot start on request, starting at login instead: {err:#}");
            remove_systemd(&dir, &run_command, &|| {})?;
            keep_ports_after_exit();
            return Ok(EngineStart::AtLogin);
        }
        if let Some(file) = registered_file() {
            // Still listening when this window started without a library and so took no ports.
            release_os_sockets(&file);
            return_ports_on_exit(&file);
        }
        Ok(EngineStart::OnRequest)
    }

    // ------------------------------------------------------------ Zotero

    /// Where Zotero is looked for on this computer.
    pub(super) fn zotero_places() -> LocateOptions {
        let mut options = LocateOptions::default();
        // On Windows the shared code knows the install folders.
        if !cfg!(windows) {
            let home = zn_base::util::platform_dirs::home_dir(
                &zn_base::util::platform_dirs::DirInput::default(),
            );
            let mut programs = vec![
                "/Applications/Zotero.app".to_owned(),
                format!("{home}/Applications/Zotero.app"),
                "/opt/zotero/zotero".to_owned(),
                "/usr/share/applications/zotero.desktop".to_owned(),
                format!("{home}/.local/share/applications/zotero.desktop"),
                "/var/lib/flatpak/app/org.zotero.Zotero".to_owned(),
                format!("{home}/.local/share/flatpak/app/org.zotero.Zotero"),
                "/snap/zotero-snap".to_owned(),
            ];
            if let Some(path) = std::env::var_os("PATH") {
                programs.extend(
                    std::env::split_paths(&path)
                        .map(|dir| dir.join("zotero").to_string_lossy().into_owned()),
                );
            }
            options.exe_candidates = Some(programs);
        }
        options
    }

    pub(super) fn zotero_present(options: &LocateOptions) -> bool {
        // Only whether a library exists: opening it to count items would be slow.
        let look = |dir: &str| {
            let database = Path::new(dir).join("zotero.sqlite");
            DataDirInfo {
                dir: dir.to_owned(),
                exists: Path::new(dir).exists(),
                has_database: database.exists(),
                database_path: database.to_string_lossy().into_owned(),
                size_bytes: None,
                item_count: None,
                collection_count: None,
                attachment_count: None,
                last_modified: None,
                has_storage_folder: false,
                readable: false,
                error: None,
            }
        };
        let found = locate_zotero_with(options, false, &NativeFs, &look, &str::to_owned);
        !found.profiles.is_empty() || found.recommended.is_some() || found.installed_exe.is_some()
    }

    #[cfg(test)]
    mod tests;
}
