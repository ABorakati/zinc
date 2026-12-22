use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use zn_connector::connector::session::SessionManager;
use zn_engine_ctl::zotero_compat::on_demand::claim;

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
