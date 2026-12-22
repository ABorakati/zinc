use std::cell::RefCell;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use zn_connector::connector::session::SessionManager;

use super::*;
use crate::connector_server::{ConnectorServerConfig, ConnectorServerHandle, UiSelectionState};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zn-on-demand-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn units(exe: &str) -> Vec<(&'static str, String)> {
    vec![
        (SYSTEMD_SOCKET, systemd_socket_unit(&[23116, 23119, 23120])),
        (
            SYSTEMD_SERVICE,
            systemd_service_unit(Path::new(exe)).expect("service unit"),
        ),
    ]
}

/// A stand-in for `systemctl` that makes the links the real one makes.
fn fake_systemctl<'a>(
    dir: &'a Path,
    log: &'a RefCell<Vec<String>>,
) -> impl Fn(&str, &[&str]) -> anyhow::Result<()> + 'a {
    move |program, args| {
        log.borrow_mut().push(format!("{program} {}", args.join(" ")));
        let link = systemd_wants_link(dir);
        if args.contains(&"enable") {
            fs::create_dir_all(link.parent().expect("parent"))?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(dir.join(SYSTEMD_SOCKET), &link)?;
        } else if args.contains(&"disable") {
            fs::remove_file(&link)?;
        }
        Ok(())
    }
}

#[test]
fn the_os_listens_only_on_ports_that_are_switched_on() {
    let all = engine_ports(&ZoteroCompatSettings::default());
    assert_eq!(all[..2], [23116, 23119]);
    assert_eq!(all[2], configured_api_port());
    let own_port_only = engine_ports(&ZoteroCompatSettings {
        zotero_port_enabled: false,
        word_processor_port_enabled: false,
        ..Default::default()
    });
    assert_eq!(own_port_only, [configured_api_port()]);

    let unit = systemd_socket_unit(&[23116, 23120]);
    assert!(unit.contains("[Socket]\nListenStream=127.0.0.1:23116\nListenStream=127.0.0.1:23120\n"));
    assert!(!unit.contains("23119"));
    assert!(unit.contains("WantedBy=sockets.target"));
}

#[test]
fn service_unit_quotes_the_program_path() {
    let unit = systemd_service_unit(Path::new("/home/Ann B/100%/Zinc.AppImage"))
        .expect("absolute path");
    assert!(
        unit.contains(r#"ExecStart="/home/Ann B/100%%/Zinc.AppImage" --serve --on-demand"#),
        "{unit}"
    );
    assert!(unit.contains("KillMode=process\n"));
    for refused in [
        "zinc-gpui",
        "/tmp/a\nExecStart=/bin/sh",
        r#"/tmp/a"b/zinc-gpui"#,
        "/tmp/a'b/zinc-gpui",
        r"/tmp/a\b/zinc-gpui",
    ] {
        assert!(systemd_service_unit(Path::new(refused)).is_err(), "{refused}");
    }
}

#[test]
fn launch_agent_listens_on_each_port_and_leaves_picker_windows_alone() {
    let plist = launchd_plist(Path::new("/Applications/A & B.app/zinc-gpui"), &[23116, 23120]);
    assert!(plist.contains("<string>org.zinc.app.engine</string>"));
    assert!(plist.contains(
        "<string>/Applications/A &amp; B.app/zinc-gpui</string>\n    \
         <string>--serve</string>\n    <string>--on-demand</string>"
    ));
    assert_eq!(plist.matches("<key>SockServiceName</key>").count(), 2);
    assert!(plist.contains("<string>23116</string>") && plist.contains("<string>23120</string>"));
    assert!(plist.contains("<key>AbandonProcessGroup</key>\n  <true/>"));
    assert!(!plist.contains("RunAtLoad"), "only a request starts the engine");
}

#[cfg(unix)]
#[test]
fn registering_twice_asks_systemd_once_and_removing_leaves_nothing() {
    let dir = TempDir::new("register");
    let log = RefCell::new(Vec::new());
    let systemctl = fake_systemctl(&dir.0, &log);

    install_systemd(&dir.0, &units("/opt/zinc"), &systemctl).expect("install");
    assert_eq!(
        log.take(),
        [
            "systemctl --user daemon-reload",
            "systemctl --user enable zinc-engine.socket",
        ]
    );
    install_systemd(&dir.0, &units("/opt/zinc"), &systemctl).expect("nothing to do");
    assert!(log.take().is_empty());

    let stopped = RefCell::new(0);
    remove_systemd(&dir.0, &systemctl, &|| *stopped.borrow_mut() += 1).expect("remove");
    assert_eq!(
        log.take()[0],
        "systemctl --user disable --now zinc-engine.socket"
    );
    assert_eq!(stopped.take(), 1, "a running engine still has the ports");
    assert!(!dir.0.join(SYSTEMD_SOCKET).exists());
    assert!(!dir.0.join(SYSTEMD_SERVICE).exists());
    assert!(!systemd_wants_link(&dir.0).is_symlink());

    remove_systemd(&dir.0, &systemctl, &|| panic!("nothing runs")).expect("already removed");
    assert!(log.take().is_empty());
}

#[test]
fn without_systemd_no_unit_files_stay_behind() {
    let dir = TempDir::new("no-systemd");
    let failing = |_: &str, _: &[&str]| anyhow::bail!("Failed to connect to bus");
    assert!(install_systemd(&dir.0, &units("/opt/zinc"), &failing).is_err());
    assert!(!dir.0.join(SYSTEMD_SOCKET).exists());
    assert!(!dir.0.join(SYSTEMD_SERVICE).exists());
}

#[cfg(unix)]
#[test]
fn the_os_listens_again_when_the_process_is_gone_unless_called_off() {
    let dir = TempDir::new("return");
    let unit = dir.0.join("unit");
    fs::write(&unit, "").expect("unit file");
    let unit = unit.to_str().expect("path");
    let helper = |mark: &Path| {
        spawn_return_helper(unit, &["touch", mark.to_str().expect("path")]).expect("sh")
    };

    let returned = dir.0.join("returned");
    let mut child = helper(&returned);
    std::thread::sleep(Duration::from_millis(100));
    assert!(matches!(child.try_wait(), Ok(None)), "waits for the process");
    // What the kernel does with the pipe when the process ends or crashes.
    drop(child.stdin.take());
    assert!(child.wait().expect("helper").success());
    assert!(returned.exists());

    let called_off = dir.0.join("called-off");
    dismiss_return_helper(helper(&called_off));
    assert!(!called_off.exists());

    fs::remove_file(unit).expect("unregister");
    let unregistered = dir.0.join("unregistered");
    let mut child = helper(&unregistered);
    drop(child.stdin.take());
    let _ = child.wait();
    assert!(!unregistered.exists());
}

#[test]
fn a_picker_finds_the_display_the_engine_was_not_told_about() {
    let told = desktop_vars(
        "HOME=/home/a\nWAYLAND_DISPLAY=wayland-1\nXDG_CURRENT_DESKTOP=KDE\nXAUTHORITY=$'/a b'\nDISPLAY=\n",
    );
    assert_eq!(
        told,
        [
            ("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned()),
            ("XDG_CURRENT_DESKTOP".to_owned(), "KDE".to_owned()),
        ]
    );

    let dir = TempDir::new("display");
    let (runtime, x11) = (dir.0.join("run"), dir.0.join("x11"));
    fs::create_dir_all(&runtime).expect("runtime dir");
    fs::create_dir_all(&x11).expect("X11 dir");
    assert_eq!(find_display(&runtime, &x11), None);
    fs::write(x11.join("X1"), "").expect("X11 socket");
    assert_eq!(
        find_display(&runtime, &x11),
        Some(("DISPLAY".to_owned(), ":1".to_owned()))
    );
    fs::write(runtime.join("wayland-0.lock"), "").expect("lock file");
    fs::write(runtime.join("wayland-0"), "").expect("Wayland socket");
    assert_eq!(
        find_display(&runtime, &x11),
        Some(("WAYLAND_DISPLAY".to_owned(), "wayland-0".to_owned()))
    );
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|socket| socket.local_addr())
        .expect("free port")
        .port()
}

#[test]
fn a_second_engine_gives_way_and_waits_only_for_one_that_leaves() {
    let ui = Arc::new(UiSelectionState::new());
    let mut server = ConnectorServerHandle::start_with_shared(
        ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        },
        Arc::default(),
        Arc::clone(&ui),
        Arc::new(SessionManager::new()),
    )
    .expect("server");
    let port = server.port();
    let wait = Duration::from_secs(20);
    assert!(claim(port, &[port], wait).is_none(), "the desktop app has it");
    ui.set_is_daemon(true);
    assert!(claim(port, &[port], wait).is_none(), "another engine has it");

    ui.request_handoff();
    let next = std::thread::spawn(move || claim(port, &[port], Duration::ZERO));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!next.is_finished(), "the leaving engine still has the port");
    server.begin_drain(false);
    server.finish_drain();
    let claimed = next.join().expect("claim").expect("the port is free now");
    assert!(claimed.has(port));
}

#[test]
fn an_engine_claims_free_ports_and_does_without_foreign_ones() {
    let foreign = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let foreign_port = foreign.local_addr().expect("address").port();
    let own = free_port();
    let claimed = claim(own, &[foreign_port, own], Duration::ZERO).expect("claimed");
    assert!(claimed.has(own));
    assert!(!claimed.has(foreign_port));
}

#[test]
fn zotero_counts_as_present_once_installed_or_set_up() {
    let dir = TempDir::new("zotero");
    let home = dir.0.join("home");
    let profiles = dir.0.join("profiles");
    let program = dir.0.join("zotero");
    fs::create_dir_all(&home).expect("home");
    let options = LocateOptions {
        home: Some(home.to_string_lossy().into_owned()),
        profiles_dir: Some(profiles.to_string_lossy().into_owned()),
        env: Some(Default::default()),
        exe_candidates: Some(vec![program.to_string_lossy().into_owned()]),
        ..Default::default()
    };
    assert!(!zotero_present(&options));

    fs::write(&program, "").expect("program");
    assert!(zotero_present(&options), "installed");
    fs::remove_file(&program).expect("uninstall");

    fs::create_dir_all(home.join("Zotero")).expect("data folder");
    assert!(!zotero_present(&options), "an empty folder is not a library");
    fs::write(home.join("Zotero/zotero.sqlite"), "").expect("library");
    assert!(zotero_present(&options), "has a library");
    fs::remove_dir_all(home.join("Zotero")).expect("remove library");

    fs::create_dir_all(profiles.join("abc.default")).expect("profile");
    fs::write(profiles.join("abc.default/prefs.js"), "").expect("prefs");
    assert!(zotero_present(&options), "has a profile");
}

#[test]
fn watched_documents_start_the_engine_at_login_and_never_change_the_users_own_choice() {
    let own = ZoteroCompatSettings {
        start_at_login: true,
        background_mode: BackgroundServiceMode::SystemTray,
        ..Default::default()
    };
    let tray = (true, BackgroundServiceMode::SystemTray);
    assert_eq!(at_login(&own, EngineStart::OnRequest, true), tray);
    assert_eq!(at_login(&own, EngineStart::OnRequest, false), tray, "last folder removed");

    let none = ZoteroCompatSettings::default();
    let engine = (true, BackgroundServiceMode::HeadlessDaemon);
    assert_eq!(at_login(&none, EngineStart::OnRequest, true), engine);
    assert_eq!(at_login(&none, EngineStart::Off, true), engine);
    assert!(!at_login(&none, EngineStart::OnRequest, false).0);
    assert_eq!(at_login(&none, EngineStart::AtLogin, false), engine);
}

#[test]
fn an_engine_that_only_watches_documents_leaves_zoteros_ports_alone() {
    let off = ZoteroCompatSettings {
        engine_on_demand: Some(false),
        ..Default::default()
    };
    let ports = |settings: &ZoteroCompatSettings, watching| {
        let used = engine_settings(settings.clone(), watching);
        (used.zotero_port_enabled, used.word_processor_port_enabled)
    };
    assert_eq!(ports(&off, true), (false, false));
    assert_eq!(ports(&off, false), (true, true), "`--serve` by hand");
    for asked in [
        ZoteroCompatSettings {
            engine_on_demand: Some(true),
            ..off.clone()
        },
        ZoteroCompatSettings {
            start_at_login: true,
            ..off.clone()
        },
        ZoteroCompatSettings {
            background_mode: BackgroundServiceMode::HeadlessDaemon,
            ..off.clone()
        },
    ] {
        assert_eq!(ports(&asked, true), (true, true));
    }
}
